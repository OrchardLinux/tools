//! Carries out the asset effects: downloads pinned files into the cache and
//! builds the peripheral firmware. Each effect runs on its own thread and
//! reports back as an [`Event`]. Nothing here talks to a device.
use crate::kernel_package::{self, Package};
use crate::release::{self, Receipt, Release};
use std::collections::{BTreeSet, HashMap};
use orchard_boards::firmware_build::{self, Request};
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use orchard_flow::assets::{palera1n_pin, PALERA1N_RELEASE};
use orchard_flow::{Asset, Cause, Device, Effect, Event};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK: usize = 8 << 20;

/// A resolved kernel package and its cached file, or None when none is
/// published for exactly the layer.
pub type Resolved = Option<(Package, PathBuf)>;

/// One exact release-index view retained by an executor. The outer index and
/// selected manifest receipts stay with the parsed release so recovery route
/// preparation and the later installer share one resolved source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseSnapshot {
    pub index: Receipt,
    pub selected: Receipt,
    pub release: Release,
}

/// A local file's hash as checked, with the size and modification time it had.
type Checked = (String, u64, Option<std::time::SystemTime>);

/// A tool that starts a device, fetched ahead of its use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Palera1n { two: bool },
    Checkra1n,
    /// The iBSS route's way into the boot ROM.
    Gaster,
    /// The app the helper app is put into.
    Host(crate::access_dopamine::Host),
}

/// The tools of the helper and the start in effect in `flow`.
pub fn tools_of(app: orchard_flow::App, flow: &orchard_flow::Flow) -> Vec<Tool> {
    use orchard_flow::{Helper, Start};
    let two = flow.options.palera1n == orchard_flow::Palera1n::Two;
    let mut tools = Vec::new();
    let mut add = |tool| {
        if !tools.contains(&tool) {
            tools.push(tool);
        }
    };
    if app == orchard_flow::App::Installer {
        match flow.helper() {
            Some(Helper::Palera1n) => add(Tool::Palera1n { two }),
            Some(Helper::Checkra1n) => add(Tool::Checkra1n),
            Some(Helper::Dopamine) => add(Tool::Host(crate::access_dopamine::Host::Dopamine)),
            Some(Helper::Amethyst) => add(Tool::Host(crate::access_dopamine::Host::Amethyst)),
            None => {}
        }
    }
    // Out of pwned DFU mode only iBSS starts; elsewhere what is chosen.
    let device = flow.state.device();
    let needs_pwned = device.is_some_and(|d| d.routes.needs_pwned());
    match device.and_then(|d| orchard_flow::rules::start(&flow.options, d, needs_pwned)) {
        Some(Start::Palera1n) => add(Tool::Palera1n { two }),
        Some(Start::Checkra1n) => add(Tool::Checkra1n),
        Some(Start::Ibss) => add(Tool::Gaster),
        None => {}
    }
    tools
}

#[derive(Clone)]
pub struct Executor {
    /// A board data directory given for development (`--data`).
    explicit_data: Option<PathBuf>,
    /// The board data in use, once resolved.
    data: Arc<Mutex<Option<PathBuf>>>,
    /// The immutable run-local board data, once the resize coordinator has
    /// frozen the source selected by these options.
    board_data_snapshot: Arc<Mutex<Option<crate::board_data_snapshot::Snapshot>>>,
    /// Authenticated bytes retained from the frozen snapshot. Every worker
    /// clone shares this catalog and stops reopening board-data paths.
    catalog: Arc<Mutex<Option<orchard_boards::catalog::Catalog>>>,
    /// Where finished files go, named by their SHA-256.
    cache: PathBuf,
    events: Sender<Event>,
    release: Arc<Mutex<Option<ReleaseSnapshot>>>,
    /// The release's manifest for the 32-bit boards, once read.
    release_arm: Arc<Mutex<Option<ReleaseSnapshot>>>,
    /// Where the release index is: the published one, or a local build's.
    index: String,
    /// A companion built into a directory, until the installer embeds it.
    companion: Option<PathBuf>,
    /// The built overlay and the token in it.
    overlay: Arc<Mutex<Option<(PathBuf, String)>>>,
    /// Each board's kernel package once resolved: the package and its cached
    /// file, or None when none is published for exactly the board's layer.
    kernel: Arc<Mutex<HashMap<String, Resolved>>>,
    /// Local files already checked against their hash, with the size and
    /// modification time they had then: hashed once, not before every use
    /// (the root image is 747 MB, about 3 s each time).
    verified: Arc<Mutex<HashMap<PathBuf, Checked>>>,
    /// The tools the next fetch of them brings (`want`).
    wanted: Arc<Mutex<Vec<Tool>>>,
    /// A Pongo to use instead of the release's (`--pongo`, testing a build).
    pongo: Option<PathBuf>,
    /// The install goes into this disk file instead of the device's storage.
    disk_file: Option<crate::disk_file::DiskFile>,
    /// The boot route asked for (`--boot`, else ORCHARD_BOOT).
    boot: Option<String>,
    /// An m1n1 for the launcher to start instead of the published one
    /// (testing a build): the form the boot route takes.
    m1n1: Option<PathBuf>,
    /// A platform whose layer is a file on this computer, taken in place of
    /// the release's own (`install --kernel`).
    platform: Option<release::Platform>,
    /// One download per file at a time: whoever comes second waits and takes
    /// the finished file (two writers on one partial file broke each other).
    downloads: Arc<Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>>,
    tools: Arc<Mutex<Option<crate::orchard_tools::Tools>>>,
    /// Each device's serial number, where iBoot gave it (recovery mode).
    serials: Arc<Mutex<HashMap<String, String>>>,
}

impl Executor {
    /// `data`: a board data directory to use instead of the release's.
    /// Where flow events go (palera1n's progress, from chain.rs).
    pub fn events(&self) -> Sender<Event> {
        self.events.clone()
    }

    pub fn new(data: Option<&Path>, cache: &Path, events: Sender<Event>) -> Executor {
        Executor { explicit_data: data.map(Path::to_owned), data: Arc::default(), board_data_snapshot: Arc::default(), catalog: Arc::default(), cache: cache.to_owned(), events, release: Arc::default(), release_arm: Arc::default(), kernel: Arc::default(), index: String::new(), companion: None, overlay: Arc::default(), verified: Arc::default(), pongo: None, disk_file: None, boot: crate::flags::boot(), m1n1: None, platform: None, downloads: Arc::default(), tools: Arc::default(), wanted: Arc::default(), serials: Arc::default() }
    }

    /// The tools the next `Fetch(Asset::Palera1n)` brings.
    pub fn want(&self, tools: Vec<Tool>) {
        *self.wanted.lock().expect("wanted lock") = tools;
    }

    /// A device's serial number was seen (iBoot says it in recovery mode).
    pub fn note_serial_number(&self, device: &str, serial: &str) {
        self.serials.lock().expect("serials lock").insert(device.to_owned(), serial.to_owned());
    }

    /// The serial number of a device, where one was seen.
    pub fn serial_number(&self, device: &str) -> Option<String> {
        self.serials.lock().expect("serials lock").get(device).cloned()
    }

    /// Starts the work an effect names. Effects that are not assets are left
    /// to other executors.
    pub fn run(&self, effect: &Effect, device: Option<&Device>) {
        let chain: Option<fn(&Executor, &Device) -> Result<()>> = match effect {
            Effect::BootInstallEnv(_) => Some(crate::chain::boot_install_env),
            Effect::BootIpadosWithOverlay(_) => Some(crate::chain::boot_ipados),
            _ => None,
        };
        if let (Some(chain), Some(device)) = (chain, device) {
            let (me, device) = (self.clone(), device.clone());
            std::thread::spawn(move || {
                if let Err(e) = chain(&me, &device) {
                    let _ = me.events.send(Event::ChainFailed(e.to_string()));
                }
            });
            return;
        }
        let Effect::Fetch(asset) = effect else { return };
        let (me, asset, board) = (self.clone(), *asset, device.map(|d| d.board.clone()));
        std::thread::spawn(move || {
            // Network trouble is normal: tried again quietly, waiting a
            // little longer each time. Only what retrying can't fix (a file
            // that doesn't match, a board the release lacks) or a network
            // gone for minutes reaches the user.
            const WAITS: [u64; 9] = [2, 3, 5, 10, 15, 30, 30, 60, 60];
            let mut waits = WAITS.iter();
            let event = loop {
                match me.fetch(asset, board.as_deref()) {
                    Ok(()) => break Event::AssetReady(asset),
                    Err(e) if matches!(e.code, Code::Network | Code::Io | Code::Timeout) => match waits.next() {
                        Some(&secs) => {
                            eprintln!("fetch {asset:?}: {e}; again in {secs} s");
                            std::thread::sleep(std::time::Duration::from_secs(secs));
                        }
                        None => break Event::AssetFailed(asset, Cause::Network, format!("{e} (still failing after several minutes)")),
                    },
                    // A recipe or file the installer can't use is not a
                    // connection problem; saying so sends the user the wrong way.
                    Err(e) if matches!(e.code, Code::Format | Code::Unsupported) => break Event::AssetFailed(asset, Cause::Data, e.to_string()),
                    Err(e) => break Event::AssetFailed(asset, Cause::Other, e.to_string()),
                }
            };
            let _ = me.events.send(event);
        });
    }

    fn fetch(&self, asset: Asset, board: Option<&str>) -> Result<()> {
        let need_board = || board.ok_or_else(|| Error::new(Code::NotFound, "no board known yet"));
        match asset {
            Asset::RootImage => {
                let rel = match board {
                    Some(board) => self.release_for(board)?,
                    None => self.release()?,
                };
                self.download(&rel.root_map)?;
                *ROOT_IMAGE.lock().expect("root image lock") = Some((rel.root.sha256.clone(), 0, rel.root.bytes));
                self.download(&rel.root).map(drop)
            }
            Asset::PlatformLayer => {
                let board = need_board()?;
                let rel = self.release_for(board)?;
                let platform = rel.platform_for(board).ok_or_else(|| {
                    Error::new(Code::NotFound, format!("{} {} does not cover {board} yet", rel.name, rel.version))
                })?;
                self.download(&platform.layer).map(drop)
            }
            Asset::Chain => {
                let tools = self.orchard_tools()?;
                self.download(&tools.pongo)?;
                self.download(&tools.m1n1)?;
                if self.index.is_empty() {
                    return Ok(());
                }
                let rel = match board {
                    Some(board) => self.release_for(board)?,
                    None => self.release()?,
                };
                self.download(&rel.install_tools).map(drop)
            }
            Asset::Firmware => {
                let board = need_board()?;
                let out = self.firmware_dir(board);
                // Every file the board's recipe names, or none: a step this
                // version lacks ends the install with what is missing,
                // instead of leaving the device without that firmware.
                let request = Request::Peripheral { skip_unsupported: false };
                let store = self.cache.join("store");
                firmware_build::build_from_catalog(
                    &self.catalog()?,
                    Some(&store),
                    board,
                    &out,
                    &request,
                )
                .map(drop)
            }
            // The tools the helper and the start in effect run: each is
            // also fetched where it is used, so one missing here only
            // costs its wait there.
            Asset::Palera1n => {
                let wanted = self.wanted.lock().expect("wanted lock").clone();
                for tool in wanted {
                    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
                    match tool {
                        Tool::Palera1n { two } => {
                            use orchard_flow::assets::{palera1n_2_pin, PALERA1N_2_RELEASE};
                            // The one that runs: 2.4 when chosen, else the
                            // environment's (ORCHARD_PALERA1N_BETA=0) or 3.0.
                            let pinned = if two { palera1n_2_pin(os, arch).map(|p| (p, PALERA1N_2_RELEASE)) } else { crate::flags::palera1n_pin() };
                            let (pin, release) = pinned.ok_or_else(|| Error::new(Code::NotFound, "palera1n publishes no build for this computer"))?;
                            // Fetched again when the options change: which one.
                            eprintln!("fetch tools: palera1n {}", release.rsplit('/').next().unwrap_or(release));
                            self.palera1n(pin, release)?;
                        }
                        Tool::Checkra1n => {
                            if let Some((pin, release)) = crate::flags::checkra1n_pin() {
                                eprintln!("fetch tools: checkra1n from {release}");
                                self.palera1n(pin, release)?;
                            }
                        }
                        Tool::Gaster => {
                            use orchard_device::host::Connect;
                            let store = orchard_cache::store::Store::open(Some(&self.cache))?;
                            orchard_usb::Host.gaster_worker(&store)?;
                        }
                        Tool::Host(host) => crate::access_dopamine::fetch(self, host)?,
                    }
                }
                Ok(())
            }
            Asset::KernelPackage => {
                let board = need_board()?;
                let rel = self.release_for(board)?;
                let layer = &rel
                    .platform_for(board)
                    .ok_or_else(|| Error::new(Code::NotFound, format!("{} does not cover {board} yet", rel.name)))?
                    .layer;
                let layer_bytes = std::fs::read(self.download(layer)?)?;
                let found = match kernel_package::resolve(&rel.base, &layer_bytes, &layer.sha256)? {
                    Some(pkg) => {
                        let receipt = Receipt {
                            url: pkg.url.clone(),
                            bytes: pkg.bytes,
                            sha256: pkg.sha256.clone(),
                            expanded_bytes: None,
                        };
                        let path = self.download(&receipt)?;
                        Some((pkg, path))
                    }
                    None => None,
                };
                self.kernel.lock().expect("kernel lock").insert(board.to_owned(), found);
                Ok(())
            }
            Asset::Overlay => {
                // A companion directory given for development, else the built-in one.
                let companion = match &self.companion {
                    Some(dir) => crate::overlay::Companion::from_dir(dir)?,
                    None => crate::overlay::Companion::embedded()?,
                };
                let pin = palera1n_pin(std::env::consts::OS, std::env::consts::ARCH)
                    .ok_or_else(|| Error::new(Code::NotFound, "palera1n publishes no build for this computer"))?;
                let receipt = Receipt { url: format!("{PALERA1N_RELEASE}/{}", pin.asset), bytes: pin.size, sha256: pin.sha256.into(), expanded_bytes: None };
                let executable = crate::tools::executable(&self.download(&receipt)?, pin)?;
                let identity = crate::overlay::Identity::random();
                let image = crate::overlay::build(&executable, &companion, &identity)?;
                let dir = self.cache.join("overlays");
                std::fs::create_dir_all(&dir)?;
                let token = identity.token_hex();
                let path = dir.join(format!("overlay-{}.dmg", &token[..16]));
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
                    file.write_all(&image)?;
                }
                // Kept with the overlay so a relaunch can reach the companion again.
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let current = dir.join("current.json");
                    let _ = std::fs::remove_file(&current);
                    let record = serde_json::json!({"path": path, "token": token}).to_string();
                    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&current)?.write_all(record.as_bytes())?;
                }
                *self.overlay.lock().expect("overlay lock") = Some((path, token));
                Ok(())
            }
        }
    }

    /// The palera1n executable, unpacked from its verified package.
    /// A pinned tool's executable (palera1n, checkra1n), downloaded and
    /// unpacked once.
    pub fn palera1n(&self, pin: &orchard_flow::assets::Pin, release: &str) -> Result<PathBuf> {
        let receipt = Receipt {
            url: format!("{release}/{}", pin.asset),
            bytes: pin.size,
            sha256: pin.sha256.into(),
            expanded_bytes: None,
        };
        let package = self.download(&receipt)?;
        crate::tools::install(&package, pin, &self.cache.join("tools"))
    }

    /// A new log file for a tool's output, under the cache's `logs/`.
    pub fn log_file(&self, tool: &str) -> Result<(std::fs::File, PathBuf)> {
        let dir = self.cache.join("logs");
        std::fs::create_dir_all(&dir)?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let path = dir.join(format!("{tool}-{stamp}.log"));
        Ok((std::fs::File::create(&path)?, path))
    }

    /// Uses this Pongo for every boot instead of the release's.
    pub fn with_pongo(mut self, path: &Path) -> Executor {
        self.pongo = Some(path.to_owned());
        self
    }

    /// Installs into a disk file on this computer instead of the device's storage.
    pub fn with_disk_file(mut self, disk: crate::disk_file::DiskFile) -> Executor {
        self.disk_file = Some(disk);
        self
    }

    pub fn disk_file(&self) -> Option<&crate::disk_file::DiskFile> {
        self.disk_file.as_ref()
    }

    /// Has the launcher start this m1n1 instead of the published one.
    pub fn with_m1n1(mut self, path: &Path) -> Executor {
        self.m1n1 = Some(path.to_owned());
        self
    }

    /// Installs this platform's layer from a file on this computer instead
    /// of the release's: on every board `platform` names, also one the
    /// release does not list. The file is checked like a download.
    pub fn with_platform_layer(mut self, platform: release::Platform) -> Executor {
        self.platform = Some(platform);
        self
    }

    /// The launcher's m1n1 given for this run, if one was.
    pub fn given_m1n1(&self) -> Result<Option<Vec<u8>>> {
        self.m1n1.as_deref().map(|path| std::fs::read(path).map_err(|e| Error::new(Code::NotFound, format!("{}: {e}", path.display())))).transpose()
    }

    /// Takes this boot route instead of the first that fits.
    pub fn with_boot(mut self, name: &str) -> Executor {
        self.boot = Some(name.to_owned());
        self
    }

    /// The boot route for `board`: the one asked for, which must work on its
    /// chip, else the first in the data that does. Board data from before
    /// routes.toml has palera1n, the one route there was then.
    pub fn boot_route(&self, board: &str) -> Result<orchard_boards::routes::Route> {
        use orchard_boards::routes::{self, Kind};
        let catalog = self.catalog()?;
        if !routes::present(&catalog) && self.boot.is_none() && crate::flags::chosen_boot().is_none() {
            return Ok(routes::Route { name: "palera1n".into(), kind: Kind::Boot, ends: Some("m1n1".into()), named: false, fits: Vec::new(), source: String::new() });
        }
        let chip = catalog.chip(catalog.board(board)?.chip)?;
        // The window's Options, else what the run was started with.
        let asked = crate::flags::chosen_boot().or_else(|| self.boot.clone());
        routes::read(&catalog)?.pick(Kind::Boot, &chip, None, asked.as_deref()).cloned()
    }

    /// Fails when a boot route was asked for that the data does not have.
    pub fn check_boot(&self) -> Result<()> {
        use orchard_boards::routes::{self, Kind};
        let Some(asked) = &self.boot else { return Ok(()) };
        let catalog = self.catalog()?;
        routes::read(&catalog)?.named(Kind::Boot, asked).map(|_| ())
    }

    /// orchard's cache directory.
    pub fn cache(&self) -> &Path {
        &self.cache
    }

    /// The Pongo every boot sends: `--pongo`'s, else the release's.
    pub fn pongo_image(&self) -> Result<PathBuf> {
        match &self.pongo {
            Some(path) => Ok(path.clone()),
            None => {
                let tools = self.orchard_tools()?;
                self.download(&tools.pongo)
            }
        }
    }

    /// Orchard's tools (Pongo, m1n1, board data): orchard's newest release,
    /// looked up once per run.
    pub fn orchard_tools(&self) -> Result<crate::orchard_tools::Tools> {
        let mut slot = self.tools.lock().expect("tools lock");
        if let Some(t) = slot.as_ref() {
            return Ok(t.clone());
        }
        // The installer takes the newest now; the launcher starts with what
        // it has and refreshes in the background.
        let t = if self.index.is_empty() {
            let me = self.clone();
            crate::orchard_tools::latest(&self.cache, move |r| {
                let _ = me.download(r);
            })?
        } else {
            crate::orchard_tools::newest(&self.cache)?
        };
        *slot = Some(t.clone());
        Ok(t)
    }

    /// Uses a companion built into a directory (see `overlay::Companion::from_dir`).
    pub fn with_companion(mut self, dir: &Path) -> Executor {
        self.companion = Some(dir.to_owned());
        self
    }

    /// The overlay the Overlay asset built.
    pub fn overlay(&self) -> Result<PathBuf> {
        self.overlay
            .lock()
            .expect("overlay lock")
            .as_ref()
            .map(|(p, _)| p.clone())
            .ok_or_else(|| Error::new(Code::NotFound, "the overlay is not built yet"))
    }

    /// The token in the built overlay, which the host proves itself with to
    /// the companion.
    pub fn companion_token(&self) -> Option<String> {
        let mut slot = self.overlay.lock().expect("overlay lock");
        if slot.is_none() {
            // After a relaunch: the overlay built last, if it is still there.
            let record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(self.cache.join("overlays/current.json")).ok()?).ok()?;
            let path = PathBuf::from(record["path"].as_str()?);
            let token = record["token"].as_str()?.to_owned();
            if path.is_file() {
                *slot = Some((path, token));
            }
        }
        slot.as_ref().map(|(_, t)| t.clone())
    }

    /// The board's kernel package as the KernelPackage asset resolved it,
    /// resolved now for a board the asset didn't run for: a board told
    /// apart only later (iOS names one model for two boards, DFU mode the
    /// chip) installs its own.
    pub fn kernel_package(&self, board: &str) -> Result<Resolved> {
        if let Some(found) = self.kernel.lock().expect("kernel lock").get(board) {
            return Ok(found.clone());
        }
        self.fetch(Asset::KernelPackage, Some(board))?;
        self.kernel
            .lock()
            .expect("kernel lock")
            .get(board)
            .cloned()
            .ok_or_else(|| Error::new(Code::NotFound, "the kernel package is not resolved yet"))
    }

    /// The board data (orchard's `devices/`, `chips/`, `platforms/` …): the
    /// directory given with `--data`; else, installing from a distribution's
    /// release, the board data of the orchard release it was built on, so the
    /// routes and recipes match the kernel and boot files it installs; else
    /// (the launcher, or a release that names none) orchard's newest
    /// release's. Each is unpacked once into the cache under its hash.
    pub fn data(&self) -> Result<PathBuf> {
        let mut slot = self.data.lock().expect("data lock");
        if let Some(dir) = slot.as_ref() {
            return Ok(dir.clone());
        }
        let dir = match &self.explicit_data {
            Some(dir) => dir.clone(),
            None => {
                let receipt = self.board_data_receipt()?;
                eprintln!("board data: {}", receipt.url);
                self.board_data(&receipt)?
            }
        };
        *slot = Some(dir.clone());
        Ok(dir)
    }

    /// The board-data view shared by every worker. A prepared resize run
    /// retains authenticated bytes in memory. Ordinary flows keep their
    /// existing path-backed catalog behavior.
    pub fn catalog(&self) -> Result<orchard_boards::catalog::Catalog> {
        if let Some(catalog) = self.catalog.lock().expect("catalog lock").as_ref() {
            return Ok(catalog.clone());
        }
        let snapshot = self
            .board_data_snapshot
            .lock()
            .expect("board data snapshot lock")
            .clone();
        let catalog = match snapshot {
            Some(snapshot) => snapshot.catalog()?,
            None => orchard_boards::catalog::Catalog::open(&self.data()?)?,
        };
        let mut held = self.catalog.lock().expect("catalog lock");
        Ok(held.get_or_insert_with(|| catalog.clone()).clone())
    }

    /// Copies the selected board data into this run's private directory and
    /// switches every clone of this executor to the authenticated snapshot.
    /// Published data is unpacked from its verified archive, bypassing the
    /// mutable shared extraction cache.
    pub fn freeze_board_data(&self, run_directory: &Path) -> Result<crate::board_data_snapshot::Snapshot> {
        let receipt = match &self.explicit_data {
            Some(_) => None,
            None => Some(self.board_data_receipt()?),
        };
        self.freeze_board_data_with_receipt(run_directory, receipt)
    }

    /// Freezes the board data selected by an exact retained release view.
    /// P105 callers pass the ARMv7 snapshot so a combined index cannot fall
    /// back to its default architecture's board data.
    pub fn freeze_board_data_for_release(&self, release: &ReleaseSnapshot, run_directory: &Path) -> Result<crate::board_data_snapshot::Snapshot> {
        let retained = self.release.lock().expect("release lock").as_ref() == Some(release)
            || self.release_arm.lock().expect("arm release lock").as_ref() == Some(release);
        if !retained {
            return Err(Error::new(Code::DeviceChanged, "the board-data release snapshot is not retained by this executor"));
        }
        let receipt = match &self.explicit_data {
            Some(_) => None,
            None => Some(match &release.release.board_data {
                Some(receipt) => receipt.clone(),
                None => self.orchard_tools()?.board_data,
            }),
        };
        self.freeze_board_data_with_receipt(run_directory, receipt)
    }

    fn freeze_board_data_with_receipt(&self, run_directory: &Path, receipt: Option<Receipt>) -> Result<crate::board_data_snapshot::Snapshot> {
        let expected_root = run_directory.join("board-data");
        let mut held = self.board_data_snapshot.lock().expect("board data snapshot lock");
        if let Some(snapshot) = held.as_ref() {
            if snapshot.root() != expected_root {
                return Err(Error::new(Code::Refused, "this executor is already bound to another run's board data"));
            }
            snapshot.require_unchanged()?;
            if self.data.lock().expect("data lock").as_ref() != Some(&expected_root) {
                return Err(Error::new(Code::DeviceChanged, "the executor's frozen board-data path changed"));
            }
            if let Some(receipt) = &receipt {
                let expected = crate::board_data_snapshot::SourceReceipt::Archive {
                    bytes: receipt.bytes,
                    sha256: receipt.sha256.clone(),
                };
                if snapshot.receipt().source != expected {
                    return Err(Error::new(Code::DeviceChanged, "the frozen board data names another release archive"));
                }
            }
            let catalog = snapshot.catalog()?;
            *self.catalog.lock().expect("catalog lock") = Some(catalog);
            return Ok(snapshot.clone());
        }
        let snapshot = match &self.explicit_data {
            Some(source) => crate::board_data_snapshot::freeze_explicit(source, run_directory)?,
            None => {
                let receipt = receipt.ok_or_else(|| Error::new(Code::NotFound, "the board-data release receipt is missing"))?;
                let archive = self.download(&receipt)?;
                crate::board_data_snapshot::freeze_archive(&archive, receipt.bytes, &receipt.sha256, run_directory)?
            }
        };
        snapshot.require_unchanged()?;
        let catalog = snapshot.catalog()?;
        *self.data.lock().expect("data lock") = Some(snapshot.root().to_owned());
        *self.catalog.lock().expect("catalog lock") = Some(catalog);
        *held = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Reauthenticates the source and frozen tree retained by a prepared run.
    pub fn require_frozen_board_data(&self, expected: &crate::board_data_snapshot::Receipt) -> Result<()> {
        let actual = self.frozen_board_data_receipt()?;
        if &actual != expected {
            return Err(Error::new(Code::DeviceChanged, "the prepared board-data receipt changed"));
        }
        Ok(())
    }

    /// Reauthenticates and returns the exact receipt retained by a prepared
    /// run. A guarded install requires this snapshot to exist.
    pub fn frozen_board_data_receipt(&self) -> Result<crate::board_data_snapshot::Receipt> {
        let held = self.board_data_snapshot.lock().expect("board data snapshot lock");
        let snapshot = held.as_ref().ok_or_else(|| Error::new(Code::NotFound, "this executor has no frozen board data"))?;
        if self.data.lock().expect("data lock").as_ref().map(PathBuf::as_path) != Some(snapshot.root()) {
            return Err(Error::new(Code::DeviceChanged, "the executor's frozen board-data path changed"));
        }
        snapshot.require_unchanged()?;
        Ok(snapshot.receipt().clone())
    }

    /// Reauthenticates a frozen tree when this executor has one. Ordinary
    /// launch and install flows without a coordinator retain their existing
    /// board-data behavior.
    pub fn require_frozen_board_data_if_present(&self) -> Result<()> {
        let held = self.board_data_snapshot.lock().expect("board data snapshot lock");
        let Some(snapshot) = held.as_ref() else { return Ok(()) };
        if self.data.lock().expect("data lock").as_ref().map(PathBuf::as_path) != Some(snapshot.root()) {
            return Err(Error::new(Code::DeviceChanged, "the executor's frozen board-data path changed"));
        }
        snapshot.require_unchanged()
    }

    fn board_data_receipt(&self) -> Result<Receipt> {
        let built_on = match self.index.is_empty() {
            true => None,
            false => self.release()?.board_data,
        };
        match built_on {
            Some(receipt) => Ok(receipt),
            None => {
                if !self.index.is_empty() {
                    eprintln!("board data: the release names no orchard release it was built on; using orchard's newest");
                }
                Ok(self.orchard_tools()?.board_data)
            }
        }
    }

    /// The release's board data, unpacked under its hash (once).
    fn board_data(&self, receipt: &Receipt) -> Result<PathBuf> {
        let dir = self.cache.join("board-data").join(&receipt.sha256);
        if dir.join(BOARD_DATA_COMPLETE).is_file() {
            return Ok(dir);
        }
        let archive = std::fs::read(self.download(receipt)?)?;
        let partial = dir.with_extension("partial");
        let _ = std::fs::remove_dir_all(&partial);
        unpack_board_data(&archive, &partial)?;
        std::fs::write(partial.join(BOARD_DATA_COMPLETE), &receipt.sha256)?;
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&partial, &dir)?;
        Ok(dir)
    }

    /// The board's device tree name (without `.dtb`), from the catalog.
    pub fn devicetree(&self, board: &str) -> Result<String> {
        let b = self.catalog()?.board(board)?;
        b.dtb.ok_or_else(|| Error::new(Code::NotFound, format!("{board} names no device tree")))
    }

    /// Where the board's firmware outputs are built.
    pub fn firmware_dir(&self, board: &str) -> PathBuf {
        self.cache.join("firmware").join(board)
    }

    /// The board's firmware, built now if the Firmware asset ran for
    /// another board (one told apart only in DFU mode).
    pub fn firmware_for(&self, board: &str) -> Result<PathBuf> {
        let dir = self.firmware_dir(board);
        if !dir.exists() {
            self.fetch(Asset::Firmware, Some(board))?;
        }
        Ok(dir)
    }

    /// The release index to install from (the stamp's).
    pub fn with_index(mut self, url: &str) -> Executor {
        self.index = url.to_owned();
        self
    }

    pub fn has_release_index(&self) -> bool {
        !self.index.is_empty()
    }

    /// Installs a local release build instead of the published one: its
    /// directory (with `index.toml`), or its `index.toml`. Files are read
    /// where they are and checked like downloads.
    pub fn with_local_release(mut self, path: &Path) -> Result<Executor> {
        let path = std::fs::canonicalize(path).map_err(|e| Error::from(e).context(path.display()))?;
        let index = if path.is_dir() { path.join("index.toml") } else { path };
        self.index = format!("file://{}", index.display());
        Ok(self)
    }

    /// The current release, read once from the index.
    pub fn release(&self) -> Result<Release> {
        Ok(self.load_release_snapshot(false)?.release)
    }

    /// The release for `board`: a release has one root, and so one manifest,
    /// per architecture, and a 32-bit board takes the 32-bit one.
    pub fn release_for(&self, board: &str) -> Result<Release> {
        Ok(self.release_snapshot_for(board)?.release)
    }

    /// The exact outer index, selected manifest and parsed release retained
    /// for `board`. Repeated calls return the first resolved snapshot.
    pub fn release_snapshot_for(&self, board: &str) -> Result<ReleaseSnapshot> {
        self.load_release_snapshot(self.is_arm(board))
    }

    /// The retained 32-bit release view for a board whose architecture has
    /// already been fixed by a target-bound coordinator.
    pub fn release_snapshot_arm(&self) -> Result<ReleaseSnapshot> {
        self.load_release_snapshot(true)
    }

    /// Whether a board's chip is one of the 32-bit ones.
    pub fn is_arm(&self, board: &str) -> bool {
        let read = || -> Result<bool> {
            let catalog = self.catalog()?;
            let board = catalog.board(board)?;
            Ok(catalog.chip(board.chip)?.architecture == "arm")
        };
        read().unwrap_or(false)
    }

    fn load_release_snapshot(&self, arm: bool) -> Result<ReleaseSnapshot> {
        let mut slot = if arm { &self.release_arm } else { &self.release }.lock().expect("release lock");
        if let Some(snapshot) = slot.as_ref() {
            return Ok(snapshot.clone());
        }
        if self.index.is_empty() {
            return Err(Error::new(Code::InvalidInput, "this installer has no release to install (it isn't stamped)"));
        }
        let index = match self.index.strip_prefix("file://") {
            Some(path) => std::fs::read(path).map_err(|e| Error::from(e).context(path))?,
            None => {
                let mut http = Http::probe(&self.index, TIMEOUT)?;
                let size = http.size() as usize;
                http.fetch(0, size)?
            }
        };
        let index_receipt = Receipt { url: self.index.clone(), bytes: index.len() as u64, sha256: hex(&Sha256::digest(&index)), expanded_bytes: None };
        let text = String::from_utf8(index).map_err(|_| Error::new(Code::Format, "index is not UTF-8"))?;
        // A release's manifest given itself is read as it is; an index pins
        // the one to read.
        let (selected, mut rel) = if release::is_release(&text) {
            (index_receipt.clone(), release::parse_release(&text, release::base_of(&self.index))?)
        } else {
            let manifest = match arm {
                true => release::parse_index_arm(&text, release::base_of(&self.index))?,
                false => release::parse_index(&text, release::base_of(&self.index))?,
            };
            let bytes = std::fs::read(self.download(&manifest)?)?;
            let text = String::from_utf8(bytes).map_err(|_| Error::new(Code::Format, "release is not UTF-8"))?;
            let release = release::parse_release(&text, release::base_of(&manifest.url))?;
            (manifest, release)
        };
        if let Some(platform) = &self.platform {
            rel.set_platform(platform.clone());
        }
        let snapshot = ReleaseSnapshot { index: index_receipt, selected, release: rel };
        *slot = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Streams a pinned file into the cache, checking its size and SHA-256
    /// before it gets its final name. A file already there is reused.
    pub fn download(&self, receipt: &Receipt) -> Result<PathBuf> {
        if let Some(path) = receipt.url.strip_prefix("file://") {
            let path = Path::new(path);
            let meta = std::fs::metadata(path).ok();
            let stamp = meta.as_ref().map(|m| (m.len(), m.modified().ok()));
            let known = self.verified.lock().expect("verified lock").get(path).cloned();
            if let (Some((sha, len, at)), Some((now_len, now_at))) = (known, stamp) {
                if sha == receipt.sha256 && len == now_len && at == now_at {
                    return Ok(path.to_owned());
                }
            }
            let checked = verify_local(path, receipt)?;
            if let Some((len, at)) = stamp {
                self.verified.lock().expect("verified lock").insert(path.to_owned(), (receipt.sha256.clone(), len, at));
            }
            return Ok(checked);
        }
        let dir = self.cache.join("files");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&receipt.sha256);
        let gate = self.downloads.lock().expect("downloads lock").entry(receipt.sha256.clone()).or_default().clone();
        let _one_at_a_time = gate.lock().expect("download lock");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == receipt.bytes) {
            return Ok(path);
        }
        let partial = dir.join(format!("{}.partial", receipt.sha256));
        // What an earlier run got of it is kept and added to; the SHA-256
        // over the whole file decides at the end, as for a fresh download.
        let mut hash = Sha256::new();
        let mut offset = resume(&partial, receipt.bytes, &mut hash);
        let mut file = match offset {
            0 => std::fs::File::create(&partial)?,
            _ => std::fs::OpenOptions::new().append(true).open(&partial)?,
        };
        let mut http = Http::new(&receipt.url, receipt.bytes, TIMEOUT)?;
        while offset < receipt.bytes {
            let len = CHUNK.min((receipt.bytes - offset) as usize);
            let chunk = http.fetch(offset, len)?;
            hash.update(&chunk);
            file.write_all(&chunk)?;
            offset += chunk.len() as u64;
            if let Some((sha, done, _)) = ROOT_IMAGE.lock().expect("root image lock").as_mut() {
                if *sha == receipt.sha256 {
                    *done = offset;
                }
            }
        }
        file.sync_all()?;
        let actual = hex(&hash.finalize());
        if actual != receipt.sha256 {
            let _ = std::fs::remove_file(&partial);
            return Err(Error::new(Code::Format, format!("SHA-256 is {actual}, the release expects {}", receipt.sha256))
                .context(&receipt.url));
        }
        std::fs::rename(&partial, &path)?;
        Ok(path)
    }
}

/// The bytes of an unfinished download that are kept: all of `partial`
/// while it is shorter than the file, hashed into `hash`. Zero where there
/// is none or it can't be read; the download then starts over.
fn resume(partial: &Path, bytes: u64, hash: &mut Sha256) -> u64 {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(partial) else { return 0 };
    if !file.metadata().is_ok_and(|m| m.len() > 0 && m.len() < bytes) {
        return 0;
    }
    let mut read = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut kept = 0u64;
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                read.update(&buffer[..n]);
                kept += n as u64;
            }
            Err(_) => return 0,
        }
    }
    *hash = read;
    kept
}

/// The system image being downloaded: its SHA-256, the bytes that are in,
/// and its size.
static ROOT_IMAGE: std::sync::Mutex<Option<(String, u64, u64)>> = std::sync::Mutex::new(None);

/// How much of the system image is downloaded, in percent, while its
/// download runs.
pub fn root_image_percent() -> Option<u8> {
    let (_, done, total) = ROOT_IMAGE.lock().expect("root image lock").clone()?;
    (total > 0 && done < total).then(|| (done * 100 / total) as u8)
}

/// The parts of a board data archive that are board data.
const BOARD_DATA: &[&str] = &["devices/", "chips/", "platforms/", "features.toml", "boot-paths.toml", "routes.toml"];
/// Marks an unpacked copy as whole. Its name changes with what is kept, so
/// a copy from before `routes.toml` was kept is unpacked again.
pub const BOARD_DATA_COMPLETE: &str = ".complete-3";

/// Unpacks a board data archive (tar.gz) into `dir`: only board data, only
/// plain relative paths.
pub fn unpack_board_data(archive: &[u8], dir: &Path) -> Result<()> {
    use std::io::Read;
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(archive).take(256 << 20).read_to_end(&mut tar)?;
    let files = orchard_formats::tar::read(&tar)?.files;
    let mut kept = 0usize;
    let mut entries = BTreeSet::new();
    for file in files {
        let path = file.path.trim_start_matches("./");
        let plain = !path.is_empty() && path.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
        if !plain || !BOARD_DATA.iter().any(|k| path == k.trim_end_matches('/') || path.starts_with(k)) {
            continue;
        }
        let parts = path.split('/').collect::<Vec<_>>();
        if parts.len() > crate::board_data_snapshot::MAX_DEPTH {
            return Err(Error::new(Code::TooLarge, "board-data archive nesting is too deep"));
        }
        for depth in 1..=parts.len() {
            entries.insert(parts[..depth].join("/"));
            if entries.len() > crate::board_data_snapshot::MAX_ENTRIES {
                return Err(Error::new(Code::TooLarge, "board-data archive contains too many entries"));
            }
        }
        if kept >= crate::board_data_snapshot::MAX_FILES {
            return Err(Error::new(Code::TooLarge, "board-data archive contains too many files"));
        }
        let target = dir.join(path);
        std::fs::create_dir_all(target.parent().unwrap())?;
        std::fs::write(&target, file.data)?;
        kept += 1;
    }
    if !dir.join("devices").is_dir() || kept == 0 {
        return Err(Error::new(Code::Format, "the release's board data has no devices/"));
    }
    Ok(())
}

/// A local release file, checked in place: size, then SHA-256 while reading.
fn verify_local(path: &Path, receipt: &Receipt) -> Result<PathBuf> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| Error::from(e).context(path.display()))?;
    if file.metadata()?.len() != receipt.bytes {
        return Err(Error::new(Code::Format, "the file's size differs from the release").context(path.display()));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let actual = hex(&hash.finalize());
    if actual != receipt.sha256 {
        return Err(Error::new(Code::Format, format!("SHA-256 is {actual}, the release expects {}", receipt.sha256))
            .context(path.display()));
    }
    Ok(path.to_owned())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::tar::{write, Entry};
    use std::os::unix::fs::PermissionsExt;

    fn gz(entries: &[Entry]) -> Vec<u8> {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&write(entries).unwrap()).unwrap();
        z.finish().unwrap()
    }

    #[test]
    fn release_snapshot_keeps_one_exact_arm_index_view() {
        let dir = std::env::temp_dir().join(format!("release-snapshot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let asset = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        let release = format!(
            "schema = 2\nkind = \"orchard.install\"\nname = \"Omarchy A\"\nversion = \"1\"\n[root]\n{}[root.map]\n{}[install_tools]\n{}[platforms.armv7]\nboards = [\"p105\"]\n[platforms.armv7.layer]\n{}",
            asset("root"), asset("map"), asset("tools"), asset("layer")
        );
        let release_path = dir.join("release-armv7.toml");
        std::fs::write(&release_path, release.as_bytes()).unwrap();
        let release_sha256 = hex(&Sha256::digest(release.as_bytes()));
        let index = format!(
            "schema = 2\nkind = \"orchard.index\"\n[releases.armv7]\nurl = \"file://{}\"\nbytes = {}\nsha256 = \"{}\"\n",
            release_path.display(), release.len(), release_sha256
        );
        let index_path = dir.join("index.toml");
        std::fs::write(&index_path, index.as_bytes()).unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &dir.join("cache"), events).with_index(&format!("file://{}", index_path.display()));

        let first = executor.load_release_snapshot(true).unwrap();
        assert_eq!(first.index.bytes, index.len() as u64);
        assert_eq!(first.index.sha256, hex(&Sha256::digest(index.as_bytes())));
        assert_eq!(first.selected.sha256, release_sha256);
        assert_eq!(first.release.name, "Omarchy A");

        std::fs::write(&index_path, b"changed after resolution").unwrap();
        std::fs::write(&release_path, b"changed after resolution").unwrap();
        assert_eq!(executor.load_release_snapshot(true).unwrap(), first);
        assert_eq!(executor.clone().load_release_snapshot(true).unwrap(), first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_local_platform_layer_is_installed_and_checked_like_a_download() {
        let dir = std::env::temp_dir().join(format!("local-layer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        let manifest = format!(
            "schema = 2\nkind = \"orchard.install\"\nname = \"Distro\"\nversion = \"1\"\n[root]\n{}[root.map]\n{}[install_tools]\n{}\
             [platforms.wide]\nboards = [\"aa1\"]\n[platforms.wide.layer]\n{}",
            entry("root"),
            entry("map"),
            entry("tools"),
            entry("platform-wide.tar.gz")
        );
        std::fs::write(dir.join("release.toml"), manifest).unwrap();
        let layer = dir.join("platform-wide.tar.gz");
        std::fs::write(&layer, b"a layer built here").unwrap();
        let receipt = |sha256: String| Receipt { url: format!("file://{}", layer.display()), bytes: 18, sha256, expanded_bytes: Some(40) };
        let executor = |sha256: String| {
            let (events, _) = std::sync::mpsc::channel();
            let platform = release::Platform { name: "wide".into(), boards: vec!["aa1".into(), "bb2".into()], layer: receipt(sha256) };
            Executor::new(Some(&dir), &dir.join("cache"), events).with_local_release(&dir.join("release.toml")).unwrap().with_platform_layer(platform)
        };
        // The release's root, with this computer's layer for its platform:
        // also on a board the release does not list.
        let good = hex(&Sha256::digest(b"a layer built here"));
        let rel = executor(good.clone()).release().unwrap();
        assert!(rel.root.url.starts_with("https://"));
        let platform = rel.platform_for("bb2").unwrap();
        assert_eq!(platform.layer, receipt(good.clone()));
        let me = executor(good);
        assert_eq!(me.download(&platform.layer).unwrap(), layer);
        // Read again without hashing again, and refused once it has changed.
        assert_eq!(me.download(&platform.layer).unwrap(), layer);
        std::fs::write(&layer, b"a layer built later").unwrap();
        assert_eq!(me.download(&platform.layer).unwrap_err().code, Code::Format);
        let other = executor("1".repeat(64));
        let wrong = other.release().unwrap().platform_for("aa1").unwrap().layer.clone();
        std::fs::write(&layer, b"a layer built here").unwrap();
        assert_eq!(other.download(&wrong).unwrap_err().code, Code::Format);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two releases built on different orchard releases each install with
    /// the board data of their own; one that names none takes orchard's
    /// newest, and `--data` stays above both.
    #[test]
    fn board_data_comes_from_the_orchard_release_a_release_is_built_on() {
        let dir = std::env::temp_dir().join(format!("built-on-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = |orchard: &str| -> Receipt {
            let archive = gz(&[
                Entry { path: "devices/aa1/device.toml", mode: 0o644, data: orchard.as_bytes() },
                Entry { path: "routes.toml", mode: 0o644, data: orchard.as_bytes() },
            ]);
            let path = dir.join(format!("board-data-{orchard}.tar.gz"));
            std::fs::write(&path, &archive).unwrap();
            Receipt { url: format!("file://{}", path.display()), bytes: archive.len() as u64, sha256: hex(&Sha256::digest(&archive)), expanded_bytes: None }
        };
        let entry = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        let receipt = |r: &Receipt| format!("url = \"{}\"\nbytes = {}\nsha256 = \"{}\"\n", r.url, r.bytes, r.sha256);
        let release = |name: &str, board_data: Option<&Receipt>| {
            let mut manifest = format!(
                "schema = 2\nkind = \"orchard.install\"\nname = \"Distro\"\nversion = \"1\"\n[root]\n{}[root.map]\n{}[install_tools]\n{}\
                 [platforms.wide]\nboards = [\"aa1\"]\n[platforms.wide.layer]\n{}",
                entry("root"),
                entry("map"),
                entry("tools"),
                entry("platform-wide.tar.gz")
            );
            if let Some(r) = board_data {
                manifest += &format!("[board_data]\n{}", receipt(r));
            }
            let path = dir.join(name);
            std::fs::write(&path, manifest).unwrap();
            path
        };
        let executor = |explicit: Option<&Path>, manifest: Option<&Path>| {
            let (events, _) = std::sync::mpsc::channel();
            let e = Executor::new(explicit, &dir.join("cache"), events);
            let e = match manifest {
                Some(m) => e.with_local_release(m).unwrap(),
                None => e,
            };
            *e.tools.lock().unwrap() = Some(crate::orchard_tools::Tools { pongo: data("newest"), m1n1: data("newest"), board_data: data("newest") });
            e
        };
        let read = |e: &Executor| std::fs::read_to_string(e.data().unwrap().join("devices/aa1/device.toml")).unwrap();
        let (older, newer) = (data("0.3.17"), data("0.3.19"));
        let on_older = release("older.toml", Some(&older));
        let on_newer = release("newer.toml", Some(&newer));
        assert_eq!(read(&executor(None, Some(&on_older))), "0.3.17");
        assert_eq!(read(&executor(None, Some(&on_newer))), "0.3.19");
        // A release that names no orchard release, and the launcher (no release).
        assert_eq!(read(&executor(None, Some(&release("unnamed.toml", None)))), "newest");
        assert_eq!(read(&executor(None, None)), "newest");
        // --data (ORCHARD_DATA) is used as given.
        let given = dir.join("given");
        assert_eq!(executor(Some(&given), Some(&on_older)).data().unwrap(), given);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An unfinished download is added to: its bytes count and are part
    /// of the hash. One that is as long as the file, or gone, starts over.
    #[test]
    fn an_unfinished_download_is_continued() {
        let dir = std::env::temp_dir().join(format!("resume-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let partial = dir.join("file.partial");
        let mut hash = Sha256::new();
        assert_eq!(resume(&partial, 6, &mut hash), 0);
        std::fs::write(&partial, b"abc").unwrap();
        assert_eq!(resume(&partial, 6, &mut hash), 3);
        hash.update(b"def");
        assert_eq!(hex(&hash.finalize()), hex(&Sha256::digest(b"abcdef")));
        std::fs::write(&partial, b"abcdef").unwrap();
        assert_eq!(resume(&partial, 6, &mut Sha256::new()), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn board_data_unpacks_only_board_data() {
        let dir = std::env::temp_dir().join(format!("board-data-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let archive = gz(&[
            Entry { path: "devices/j71b/device.toml", mode: 0o644, data: b"x" },
            Entry { path: "./chips/t8010.toml", mode: 0o644, data: b"y" },
            Entry { path: "features.toml", mode: 0o644, data: b"z" },
            Entry { path: "boot-paths.toml", mode: 0o644, data: b"b" },
            Entry { path: "routes.toml", mode: 0o644, data: b"r" },
            Entry { path: "src/orchard/cli.py", mode: 0o644, data: b"no" },
            Entry { path: "devices/../../escape", mode: 0o644, data: b"no" },
        ]);
        unpack_board_data(&archive, &dir).unwrap();
        assert!(dir.join("devices/j71b/device.toml").is_file());
        assert!(dir.join("chips/t8010.toml").is_file());
        assert!(dir.join("features.toml").is_file());
        assert!(dir.join("boot-paths.toml").is_file());
        assert!(dir.join("routes.toml").is_file(), "the routes decide which helpers and starts a device has");
        assert!(!dir.join("src").exists());
        assert!(!dir.parent().unwrap().join("escape").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let empty = gz(&[Entry { path: "README.md", mode: 0o644, data: b"" }]);
        assert!(unpack_board_data(&empty, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_executor_clone_uses_and_reauthenticates_one_frozen_data_tree() {
        let dir = std::env::temp_dir().join(format!("frozen-board-data-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = dir.join("source");
        std::fs::create_dir_all(source.join("devices/p105")).unwrap();
        std::fs::create_dir_all(source.join("chips")).unwrap();
        std::fs::create_dir_all(source.join("platforms")).unwrap();
        std::fs::write(source.join("devices/p105/device.toml"), b"device").unwrap();
        std::fs::write(source.join("chips/s5l8942x.toml"), b"chip").unwrap();
        std::fs::write(source.join("platforms/apple-armv7.toml"), b"platform").unwrap();
        let run = dir.join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let executor = Executor::new(Some(&source), &dir.join("cache"), events);
        let clone = executor.clone();

        let snapshot = executor.freeze_board_data(&run).unwrap();
        assert_eq!(executor.data().unwrap(), snapshot.root());
        assert_eq!(clone.data().unwrap(), snapshot.root());
        executor.require_frozen_board_data(snapshot.receipt()).unwrap();
        assert_eq!(
            clone.freeze_board_data(&dir.join("another-run")).unwrap_err().code,
            Code::Refused
        );

        std::fs::write(source.join("devices/p105/device.toml"), b"changed").unwrap();
        assert_eq!(
            executor.require_frozen_board_data(snapshot.receipt()).unwrap_err().code,
            Code::DeviceChanged
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_frozen_release_comes_from_the_verified_archive() {
        let dir = std::env::temp_dir().join(format!("frozen-board-archive-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = gz(&[
            Entry { path: "devices/p105/device.toml", mode: 0o644, data: b"qualified" },
            Entry { path: "chips/s5l8942x.toml", mode: 0o644, data: b"chip" },
            Entry { path: "platforms/apple-armv7.toml", mode: 0o644, data: b"platform" },
        ]);
        let archive_path = dir.join("board-data.tar.gz");
        std::fs::write(&archive_path, &archive).unwrap();
        let receipt = Receipt {
            url: format!("file://{}", archive_path.display()),
            bytes: archive.len() as u64,
            sha256: hex(&Sha256::digest(&archive)),
            expanded_bytes: None,
        };
        let cache = dir.join("cache");
        let stale = cache.join("board-data").join(&receipt.sha256);
        std::fs::create_dir_all(stale.join("devices/p105")).unwrap();
        std::fs::write(stale.join("devices/p105/device.toml"), b"stale").unwrap();
        std::fs::write(stale.join(BOARD_DATA_COMPLETE), &receipt.sha256).unwrap();
        let run = dir.join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &cache, events);
        *executor.tools.lock().unwrap() = Some(crate::orchard_tools::Tools {
            pongo: receipt.clone(),
            m1n1: receipt.clone(),
            board_data: receipt,
        });

        let snapshot = executor.freeze_board_data(&run).unwrap();
        assert_eq!(
            std::fs::read(snapshot.root().join("devices/p105/device.toml")).unwrap(),
            b"qualified"
        );
        snapshot.require_unchanged().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p105_freeze_uses_the_retained_armv7_release_board_data() {
        let dir = std::env::temp_dir().join(format!("arm-board-data-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let board_data = |name: &str| {
            let archive = gz(&[
                Entry { path: "devices/p105/device.toml", mode: 0o644, data: name.as_bytes() },
                Entry { path: "chips/s5l8942x.toml", mode: 0o644, data: b"chip" },
                Entry { path: "platforms/apple-armv7.toml", mode: 0o644, data: b"platform" },
            ]);
            let path = dir.join(format!("{name}-board-data.tar.gz"));
            std::fs::write(&path, &archive).unwrap();
            Receipt { url: format!("file://{}", path.display()), bytes: archive.len() as u64, sha256: hex(&Sha256::digest(&archive)), expanded_bytes: None }
        };
        let default_data = board_data("default");
        let arm_data = board_data("armv7");
        let asset = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        let receipt_text = |receipt: &Receipt| format!("url = \"{}\"\nbytes = {}\nsha256 = \"{}\"\n", receipt.url, receipt.bytes, receipt.sha256);
        let release = |name: &str, board_data: &Receipt| {
            let manifest = format!(
                "schema = 2\nkind = \"orchard.install\"\nname = \"{name}\"\nversion = \"1\"\n[root]\n{}[root.map]\n{}[install_tools]\n{}[board_data]\n{}[platforms.armv7]\nboards = [\"p105\"]\n[platforms.armv7.layer]\n{}",
                asset("root"), asset("map"), asset("tools"), receipt_text(board_data), asset("layer")
            );
            let path = dir.join(format!("{name}.toml"));
            std::fs::write(&path, &manifest).unwrap();
            Receipt { url: format!("file://{}", path.display()), bytes: manifest.len() as u64, sha256: hex(&Sha256::digest(manifest.as_bytes())), expanded_bytes: None }
        };
        let default_release = release("Default", &default_data);
        let arm_release = release("Armv7", &arm_data);
        let index = format!(
            "schema = 2\nkind = \"orchard.index\"\n[release]\n{}[releases.armv7]\n{}",
            receipt_text(&default_release), receipt_text(&arm_release)
        );
        let index_path = dir.join("index.toml");
        std::fs::write(&index_path, index).unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &dir.join("cache"), events)
            .with_index(&format!("file://{}", index_path.display()));
        assert_eq!(executor.load_release_snapshot(false).unwrap().release.name, "Default");
        let arm = executor.release_snapshot_arm().unwrap();
        assert_eq!(arm.release.name, "Armv7");
        let run = dir.join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();

        let snapshot = executor.freeze_board_data_for_release(&arm, &run).unwrap();
        assert_eq!(
            std::fs::read(snapshot.root().join("devices/p105/device.toml")).unwrap(),
            b"armv7"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
