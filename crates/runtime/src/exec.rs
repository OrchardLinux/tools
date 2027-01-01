//! Carries out the asset effects: downloads pinned files into the cache and
//! builds the peripheral firmware. Each effect runs on its own thread and
//! reports back as an [`Event`]. Nothing here talks to a device.
use crate::kernel_package::{self, Package};
use crate::release::{self, Receipt, Release};
use std::collections::HashMap;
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

/// The tools of the helper and the start in effect in `flow`
/// ([`orchard_flow::Flow::tools`]).
pub fn tools_of(app: orchard_flow::App, flow: &orchard_flow::Flow) -> Vec<Tool> {
    use orchard_flow::assets::Tool as Named;
    flow.tools(app)
        .into_iter()
        .map(|tool| match tool {
            Named::Palera1n { two } => Tool::Palera1n { two },
            Named::Checkra1n => Tool::Checkra1n,
            Named::Gaster => Tool::Gaster,
            Named::Dopamine => Tool::Host(crate::access_dopamine::Host::Dopamine),
            Named::Amethyst => Tool::Host(crate::access_dopamine::Host::Amethyst),
        })
        .collect()
}

/// How often each thing a fetch is for has changed: the system (with its
/// channel), the orchard, the tools of the helper and start in effect (the
/// route), the board, the start the boot files are for (the chain), and
/// whether the ramdisk route is the helper.
#[derive(Default)]
struct Epochs {
    system: std::sync::atomic::AtomicU64,
    orchard: std::sync::atomic::AtomicU64,
    route: std::sync::atomic::AtomicU64,
    board: std::sync::atomic::AtomicU64,
    chain: std::sync::atomic::AtomicU64,
    ramdisk: std::sync::atomic::AtomicU64,
}

/// The epochs at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Epoch {
    system: u64,
    orchard: u64,
    route: u64,
    board: u64,
    chain: u64,
    ramdisk: u64,
}

impl Epochs {
    fn now(&self) -> Epoch {
        use std::sync::atomic::Ordering::SeqCst;
        Epoch { system: self.system.load(SeqCst), orchard: self.orchard.load(SeqCst), route: self.route.load(SeqCst), board: self.board.load(SeqCst), chain: self.chain.load(SeqCst), ramdisk: self.ramdisk.load(SeqCst) }
    }
}

/// What a start sends or reads, as a fetch ahead of it names it. Each is
/// fetched by the function the start itself calls for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    /// Orchard's Pongo and its plain m1n1 (`orchard_tools`): palera1n's and
    /// checkra1n's route.
    Pongo,
    M1n1,
    /// m1n1's Mach-O build, which a patched iBoot starts ([`M1N1_MACHO`]).
    M1n1Macho,
    /// The monitor stub of a two-stage chip ([`MONITOR_STUB`]).
    MonitorStub,
    /// The boot files Apple publishes in the board's firmware, as the
    /// `iboot` chain reads them (`boot_firmware::Plan::fetch`).
    Iboot,
    /// A 32-bit board's device tree from that firmware (`Plan::input`).
    Img3DeviceTree,
    /// The ramdisk route's programs (`Executor::ramdisk_programs`).
    RamdiskPrograms,
    /// Apple's restore system for the model (`orchard_boards::ramdisk`).
    RestoreSystem,
    /// Pongo's kernel patcher (`Executor::pongo_kernel_patcher`).
    KernelPatcher,
}

/// The files of Orchard's build the iBSS route starts, as `ibss::start_with`
/// asks for them.
pub(crate) const M1N1_MACHO: &str = "m1n1-idevice.macho";
pub(crate) const MONITOR_STUB: &str = "monitor-stub.macho";

/// What the start by `start` sends a board, beside the install tools and
/// the logo of the release: for the iBSS route m1n1's Mach-O build (not for
/// a 32-bit board, whose m1n1 is its release's), the stub where the chip
/// is two-stage, and Apple's boot files; for palera1n and checkra1n, Pongo
/// and the plain m1n1. None: for no start in particular (no device is
/// known), Pongo and the plain m1n1 as ever. A launch reads the same files
/// as an install's start (`chain::send_m1n1`): no Pongo for an iBSS device.
pub(crate) fn chain_needs(start: Option<orchard_flow::Start>, img3: bool, two_stage: bool) -> Vec<Need> {
    match start {
        Some(orchard_flow::Start::Ibss) if img3 => vec![Need::Iboot, Need::Img3DeviceTree],
        Some(orchard_flow::Start::Ibss) if two_stage => vec![Need::M1n1Macho, Need::MonitorStub, Need::Iboot],
        Some(orchard_flow::Start::Ibss) => vec![Need::M1n1Macho, Need::Iboot],
        Some(orchard_flow::Start::Palera1n | orchard_flow::Start::Checkra1n) | None => vec![Need::Pongo, Need::M1n1],
    }
}

/// What the ramdisk route's start (`ramdisk_access::start`) reads: its
/// programs, Apple's restore system, and by the chip Pongo with its kernel
/// patcher or the boot files for the patched iBSS.
pub(crate) fn ramdisk_needs(through_pongo: bool) -> Vec<Need> {
    let mut needs = vec![Need::RamdiskPrograms, Need::RestoreSystem];
    match through_pongo {
        true => needs.extend([Need::KernelPatcher, Need::Pongo]),
        false => needs.push(Need::Iboot),
    }
    needs
}

/// Whether a fetch of `asset` begun at `started` is for nothing at `now`:
/// what it is for was replaced since. Its root follows the system and
/// channel; the board's layer and firmware the orchard and the board; the
/// kernel package all three; the tools the route. The start's boot files
/// follow the orchard, the board and the start they are for; the ramdisk
/// route's files the orchard, the board and whether it is still the
/// helper. The overlay is built here, for whichever of them.
fn stale(asset: Asset, started: Epoch, now: Epoch) -> bool {
    let (system, orchard, route, board) = match asset {
        Asset::RootImage => (true, false, false, false),
        Asset::KernelPackage => (true, true, false, true),
        Asset::PlatformLayer | Asset::Firmware | Asset::Chain | Asset::Ramdisk => (false, true, false, true),
        Asset::Palera1n => (false, false, true, false),
        Asset::Overlay => (false, false, false, false),
    };
    let own = match asset {
        Asset::Chain => now.chain != started.chain,
        Asset::Ramdisk => now.ramdisk != started.ramdisk,
        _ => false,
    };
    own || (system && now.system != started.system) || (orchard && now.orchard != started.orchard) || (route && now.route != started.route) || (board && now.board != started.board)
}

/// On a fetch's thread: whether what it fetches is still needed. A
/// download asks it every moment and stops, keeping what came, on a no.
fn needed() -> bool {
    !STALE.with(|s| s.borrow().as_ref().is_some_and(|stale| stale()))
}

/// On a fetch's thread: its predicate for the reads that are handed one
/// (as [`needed`], for another thread to ask too).
fn still_needed() -> orchard_cache::http::Go {
    STALE_ANYWHERE.with(|s| s.borrow().clone()).unwrap_or_else(|| Arc::new(|| true))
}

/// What the flow's screens say of a release ([`Event::Release`]).
fn release_info(rel: &Release) -> orchard_flow::ReleaseInfo {
    orchard_flow::ReleaseInfo {
        name: rel.name.clone(),
        version: rel.version.clone(),
        account_user: rel.account_user.clone(),
        account_pin: rel.account_pin,
        // A system with its own kernel isn't started by the install:
        // nothing of it says that it is up.
        ready: rel.ready.is_some() && !rel.finishes_itself(),
        boards: rel.boards.clone(),
        no_account: rel.no_account,
        access: match rel.access {
            crate::release::Access::Ssh => orchard_flow::WayIn::Ssh,
            crate::release::Access::Adb => orchard_flow::WayIn::Adb,
        },
        own_kernel: rel.finishes_itself(),
    }
}

thread_local! {
    /// On a fetch's thread: whether a newer choice no longer needs it.
    static STALE: std::cell::RefCell<Option<Box<dyn Fn() -> bool>>> = const { std::cell::RefCell::new(None) };
    /// The same, as other threads may ask it (a read's forks).
    static STALE_ANYWHERE: std::cell::RefCell<Option<orchard_cache::http::Go>> = const { std::cell::RefCell::new(None) };
    /// On the root's fetch thread: the gate its downloads wait at.
    static WAITS_AT: std::cell::RefCell<Option<Arc<Gate>>> = const { std::cell::RefCell::new(None) };
}

/// What a start waits for comes first ([`Asset::urgent`]: the tools, the
/// boot files, the kernel, the overlay, the ramdisk route's files): while
/// one of them is fetched, the root's download waits, and goes on where it
/// was once they are here. The root is needed minutes later, by the write;
/// the others hold the device in DFU mode, and every download opens
/// several connections that would share the line with it.
#[derive(Default)]
struct Gate {
    urgent: std::sync::atomic::AtomicUsize,
}

/// An urgent fetch under way, from [`Gate::enter`] until it is dropped.
struct Urgent(Arc<Gate>);

impl Drop for Urgent {
    fn drop(&mut self) {
        self.0.urgent.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Gate {
    fn enter(self: &Arc<Gate>) -> Urgent {
        self.urgent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Urgent(self.clone())
    }

    /// Whether an urgent fetch is under way.
    fn busy(&self) -> bool {
        self.urgent.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    /// Waits until no urgent fetch is under way, for as long as `needed`.
    fn wait(&self, needed: &dyn Fn() -> bool) {
        while self.busy() && needed() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// On the root's fetch thread: whether its download waits its turn now.
fn paused() -> bool {
    WAITS_AT.with(|gate| gate.borrow().as_ref().is_some_and(|gate| gate.busy()))
}


#[derive(Clone)]
pub struct Executor {
    /// The demo's executor ([`Executor::play_demo`]): what a program reads
    /// from it is the demo's own.
    demo: Arc<std::sync::atomic::AtomicBool>,
    /// A board data directory given for development (`--data`).
    explicit_data: Option<PathBuf>,
    /// The board data in use, once resolved.
    data: Arc<ReadOnce<PathBuf>>,
    /// Where finished files go, named by their SHA-256.
    cache: PathBuf,
    events: Sender<Event>,
    release: Arc<ReadOnce<Release>>,
    /// The release's manifest for the 32-bit boards, once read.
    release_arm: Arc<ReadOnce<Release>>,
    /// Where the release index is: the published one, a local build's, or
    /// a system of orchard's list and its channel (`system:` + repository
    /// `#` channel, read when the release is), as the user chose it.
    index: Arc<Mutex<String>>,
    /// How often the system (with its channel), the orchard, the tools and
    /// the board have changed: a download started for an earlier one is no
    /// longer needed.
    epochs: Arc<Epochs>,
    /// A fetch in place of the real one, for the tests of what surrounds it.
    #[cfg(test)]
    fetcher: Option<Arc<dyn Fn(&Executor, Asset) -> Result<()> + Send + Sync>>,
    /// The root architecture the device on the cable takes, once its board
    /// is known: 0 not yet, 1 64-bit, 2 32-bit. A root fetched on a guess
    /// before stops when the device turns out to take the other one.
    root_arch: Arc<std::sync::atomic::AtomicU8>,
    /// The board that set `root_arch`: a guessed root that stops for the
    /// other architecture is fetched again for it.
    root_board: Arc<Mutex<Option<String>>>,
    /// A companion built into a directory, in place of the pinned one.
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
    /// Where the root's download waits while what a start needs is fetched.
    gate: Arc<Gate>,
    /// The system and channel chosen from orchard's list (`set_chosen`):
    /// a release read for it says so.
    chosen: Arc<Mutex<Option<orchard_flow::Chosen>>>,
    /// The tools the next fetch of them brings (`want`).
    wanted: Arc<Mutex<Vec<Tool>>>,
    /// The start the next fetch of the boot files is for (`want_chain`).
    chain_start: Arc<Mutex<Option<orchard_flow::Start>>>,
    /// The ramdisk route is the helper in effect (`want_ramdisk`), with the
    /// folder its files are taken from where one was given.
    ramdisk: Arc<Mutex<(bool, Option<PathBuf>)>>,
    /// The device the ramdisk route's files are fetched for.
    ramdisk_device: Arc<Mutex<Option<Device>>>,
    /// Held while the ramdisk route's files are fetched ahead: its start
    /// waits for that fetch rather than download the same files beside it.
    ramdisk_fetch: Arc<Mutex<()>>,
    /// A Pongo to use instead of the release's (`--pongo`, testing a build).
    pongo: Option<PathBuf>,
    /// The install goes into this disk file instead of the device's storage.
    /// The disk file the install goes into (`--disk`, or the Storage
    /// question's answer, [`Executor::use_disk_file`]); shared by every clone.
    disk_file: Arc<Mutex<Option<crate::disk_file::DiskFile>>>,
    /// The boot route asked for (`--boot`, else ORCHARD_BOOT).
    boot: Option<String>,
    /// An m1n1 for the launcher to start instead of the published one
    /// (testing a build): the form the boot route takes.
    m1n1: Option<PathBuf>,
    /// A platform whose layer is a file on this computer, taken in place of
    /// the release's own (`install --kernel`).
    platform: Option<release::Platform>,
    /// Install tools made on this computer, taken in place of the chosen
    /// Orchard's for the root architecture they are for (`true`: the 32-bit
    /// one): `install` with an orchard checkout.
    install_tools: Option<(bool, release::Receipt)>,
    /// One download per file at a time: whoever comes second waits and takes
    /// the finished file (two writers on one partial file broke each other).
    downloads: Arc<Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>>,
    tools: Arc<ReadOnce<crate::orchard_tools::Tools>>,
    /// Each device's serial number, where iBoot gave it (recovery mode).
    serials: Arc<Mutex<HashMap<String, String>>>,
    /// The Orchard the device gets (the Options' "Orchard version").
    orchard: Arc<Mutex<orchard_flow::Orchard>>,
    /// That Orchard's build, per architecture (true: 32-bit), once read.
    builds: Arc<Mutex<HashMap<bool, crate::channel::Build>>>,
}

/// What is read once for the choice in effect (the release, its board data,
/// its tools). One reader at a time; the others wait for what it finds.
/// Another choice never waits for a reader: it forgets what was read, and
/// what that reader still brings is its own, not the new choice's.
struct ReadOnce<T> {
    /// How often it was forgotten, and what was read since.
    kept: Mutex<(u64, Option<T>)>,
    reading: Mutex<()>,
}

impl<T> Default for ReadOnce<T> {
    fn default() -> ReadOnce<T> {
        ReadOnce { kept: Mutex::new((0, None)), reading: Mutex::new(()) }
    }
}

impl<T: Clone> ReadOnce<T> {
    fn kept(&self) -> std::sync::MutexGuard<'_, (u64, Option<T>)> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, read: impl FnOnce() -> Result<T>) -> Result<T> {
        if let Some(value) = &self.kept().1 {
            return Ok(value.clone());
        }
        let _one = self.reading.lock().unwrap_or_else(|e| e.into_inner());
        let choice = match &*self.kept() {
            (_, Some(value)) => return Ok(value.clone()),
            (choice, None) => *choice,
        };
        let value = read()?;
        let mut kept = self.kept();
        if kept.0 == choice {
            kept.1 = Some(value.clone());
        }
        Ok(value)
    }

    fn forget(&self) {
        let mut kept = self.kept();
        *kept = (kept.0 + 1, None);
    }

    #[cfg(test)]
    fn set(&self, value: T) {
        self.kept().1 = Some(value);
    }
}

impl Executor {
    /// `data`: a board data directory to use instead of the release's.
    /// Where flow events go (palera1n's progress, from chain.rs).
    pub fn events(&self) -> Sender<Event> {
        self.events.clone()
    }

    pub fn new(data: Option<&Path>, cache: &Path, events: Sender<Event>) -> Executor {
        Executor { demo: Arc::default(), explicit_data: data.map(Path::to_owned), data: Arc::default(), cache: cache.to_owned(), events, release: Arc::default(), release_arm: Arc::default(), kernel: Arc::default(), index: Arc::default(), epochs: Arc::default(), #[cfg(test)] fetcher: None, root_arch: Arc::default(), root_board: Arc::default(), companion: None, overlay: Arc::default(), verified: Arc::default(), pongo: None, disk_file: Arc::default(), boot: crate::flags::boot(), m1n1: None, platform: None, install_tools: None, downloads: Arc::default(), tools: Arc::default(), gate: Arc::default(), chosen: Arc::default(), wanted: Arc::default(), chain_start: Arc::default(), ramdisk: Arc::default(), ramdisk_device: Arc::default(), ramdisk_fetch: Arc::default(), serials: Arc::default(), orchard: Arc::default(), builds: Arc::default() }
    }

    /// This is the demo's executor from here on: the release it hands
    /// out is the demo's (`demo::release`), with nothing read and nothing
    /// cached. The demo's driver sets it.
    pub fn play_demo(&self) {
        self.demo.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether this is the demo's executor.
    pub fn plays_demo(&self) -> bool {
        self.demo.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The tools the next `Fetch(Asset::Palera1n)` brings. Other ones than
    /// before: a fetch of those still under way stops, and says nothing.
    pub fn want(&self, tools: Vec<Tool>) {
        let mut wanted = self.wanted.lock().expect("wanted lock");
        if *wanted != tools {
            self.epochs.route.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *wanted = tools;
        }
    }

    /// The system and channel the flow chose from orchard's list
    /// (`Effect::UseSystem`): releases read from here on are that choice's.
    pub fn set_chosen(&self, chosen: Option<orchard_flow::Chosen>) {
        *self.chosen.lock().expect("chosen lock") = chosen;
    }

    /// The start the next `Fetch(Asset::Chain)` is for ([`chain_needs`]).
    /// Another one than before: a fetch for that one still under way
    /// stops, and says nothing.
    pub fn want_chain(&self, start: Option<orchard_flow::Start>) {
        let mut wanted = self.chain_start.lock().expect("chain lock");
        if *wanted != start {
            self.epochs.chain.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *wanted = start;
        }
    }

    /// Whether the ramdisk route is the helper in effect, and the folder
    /// its files come from where one was given (`--ramdisk-files`). No
    /// longer the helper: a fetch of its files still under way stops, and
    /// says nothing.
    pub fn want_ramdisk(&self, wanted: bool, files: Option<&Path>) {
        let mut now = self.ramdisk.lock().expect("ramdisk lock");
        if now.0 != wanted {
            self.epochs.ramdisk.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        *now = (wanted, files.map(Path::to_owned));
    }

    /// Waits for a fetch of the ramdisk route's files that is under way:
    /// its start then finds them in the cache.
    pub fn ramdisk_settled(&self) {
        drop(self.ramdisk_fetch.lock());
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
        self.run_asked(effect, device, None)
    }

    /// [`Executor::run`]; `asked`: which asking of the asset a fetch
    /// answers (`Assets::asked`), handed back with what comes of it, so
    /// the flow drops the answer to an asking it has replaced.
    pub fn run_asked(&self, effect: &Effect, device: Option<&Device>, asked: Option<u32>) {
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
        if let (Asset::Ramdisk, Some(device)) = (asset, device) {
            *self.ramdisk_device.lock().expect("ramdisk device lock") = Some(device.clone());
        }
        use std::sync::atomic::Ordering::SeqCst;
        if let Some(board) = &board {
            // (As the device says it: the board data may have to be fetched
            // first, and the flow waits for this to return.)
            self.root_arch.store(if device.is_some_and(|device| device.arm) { 2 } else { 1 }, SeqCst);
            // Another board than the one before (the same unit, told apart
            // in DFU mode): what was fetched for that one is for nothing.
            let before = self.root_board.lock().expect("root board lock").replace(board.clone());
            if before.is_some_and(|b| b != *board) {
                self.epochs.board.fetch_add(1, SeqCst);
            }
        }
        // The root of a guess: the architecture it is for (0: none).
        let guessed = Arc::new(std::sync::atomic::AtomicU8::new(match (asset, &board, self.platform.as_ref().and_then(|p| p.boards.first())) {
            (Asset::RootImage, None, None) => 1,
            _ => 0,
        }));
        let root_arch = self.root_arch.clone();
        let root_board = self.root_board.clone();
        let epochs = self.epochs.clone();
        let started = epochs.now();
        let (chosen, guess) = (epochs.clone(), guessed.clone());
        // Fetched before any board was known (the launcher's Pongo and
        // m1n1): for no board, so no other board replaces it.
        let for_board = board.is_some();
        // Another system, channel, orchard, board or set of tools: nobody
        // needs it any more ([`stale`]).
        let replaced = move || {
            let now = chosen.now();
            stale(asset, started, if for_board { now } else { Epoch { board: started.board, ..now } })
        };
        // A root guessed before the device was known, which takes the other one.
        let other_arch = move || {
            let (wanted, g) = (root_arch.load(SeqCst), guess.load(SeqCst));
            g != 0 && wanted != 0 && wanted != g
        };
        let stale = {
            let (replaced, other_arch) = (replaced.clone(), other_arch.clone());
            move || replaced() || other_arch()
        };
        std::thread::spawn(move || {
            let mut board = board;
            // A newer choice stops it: its download ends between two chunks,
            // keeping what it got (it resumes if that choice comes back), and
            // nothing is reported for it.
            STALE.with(|s| *s.borrow_mut() = Some(Box::new(stale.clone())));
            let stale_now = {
                let stale = stale.clone();
                move || !stale()
            };
            STALE_ANYWHERE.with(|s| *s.borrow_mut() = Some(Arc::new(stale_now.clone())));
            FETCHING.with(|f| f.set(Some(asset)));
            if asset == Asset::RootImage {
                WAITS_AT.with(|gate| *gate.borrow_mut() = Some(me.gate.clone()));
            }
            // Network trouble is normal: tried again quietly, waiting a
            // little longer each time. Only what retrying can't fix (a file
            // that doesn't match, a board the release lacks) or a network
            // gone for minutes reaches the user.
            const WAITS: [u64; 9] = [2, 3, 5, 10, 15, 30, 30, 60, 60];
            let mut waits = WAITS.iter();
            // The root for the device's architecture in its place: the flow
            // waits for this asset, and hears of it only from here.
            let for_device = |board: &mut Option<String>| {
                let known = root_board.lock().expect("root board lock").clone();
                guessed.store(0, SeqCst);
                orchard_cache::note!("fetch {asset:?}: the device takes the other architecture's root; fetching that one");
                *board = known;
            };
            let event = loop {
                if replaced() {
                    orchard_cache::note!("fetch {asset:?}: no longer needed (another system, channel, orchard, board or tools)");
                    return;
                }
                if other_arch() {
                    for_device(&mut board);
                }
                // Every remote read of the fetch ends when it is replaced: also
                // those that take no predicate of their own (ranges of a
                // firmware, members of Apple's archives).
                // Urgent before bulk: what a start waits for holds the root's
                // download back while it is fetched, and only then. Between
                // two tries (up to a minute each, with no network) nothing
                // of it uses the line, and the root goes on.
                let urgent = asset.urgent().then(|| me.gate.enter());
                let fetched = orchard_cache::http::while_needed(Arc::new(stale_now.clone()), || me.fetch(asset, board.as_deref()));
                drop(urgent);
                match fetched {
                    _ if replaced() => {
                        orchard_cache::note!("fetch {asset:?}: stopped, no longer needed");
                        return;
                    }
                    _ if other_arch() => for_device(&mut board),
                    Ok(()) => break Event::AssetReady(asset),
                    Err(e) if matches!(e.code, Code::Network | Code::Io | Code::Timeout) => match waits.next() {
                        Some(&secs) => {
                            orchard_cache::note!("fetch {asset:?}: {e}; again in {secs} s");
                            // Replaced meanwhile: over at once, not after the wait.
                            let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
                            while std::time::Instant::now() < until && !replaced() {
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                        None => break Event::AssetFailed(asset, Cause::Network, format!("{e} (still failing after several minutes)")),
                    },
                    // A recipe or file the installer can't use is not a
                    // connection problem; saying so sends the user the wrong way.
                    Err(e) if matches!(e.code, Code::Format | Code::Unsupported) => break Event::AssetFailed(asset, Cause::Data, e.to_string()),
                    Err(e) => break Event::AssetFailed(asset, Cause::Other, e.to_string()),
                }
            };
            let event = match (event, asked) {
                (Event::AssetReady(asset), Some(asked)) => Event::AssetReadyAt(asset, asked),
                (Event::AssetFailed(asset, cause, why), Some(asked)) => Event::AssetFailedAt(asset, asked, cause, why),
                (event, _) => event,
            };
            let _ = me.events.send(event);
        });
    }

    fn fetch(&self, asset: Asset, board: Option<&str>) -> Result<()> {
        #[cfg(test)]
        if let Some(fetcher) = self.fetcher.clone() {
            return fetcher(self, asset);
        }
        let need_board = || board.ok_or_else(|| Error::new(Code::NotFound, "no board known yet"));
        match asset {
            Asset::RootImage => {
                // Before a device is known: the board a local platform is
                // built for (install --kernel --device) says its root's
                // architecture, else the 64-bit root is the likely one.
                let local = self.platform.as_ref().and_then(|p| p.boards.first());
                let chosen = self.chosen.lock().expect("chosen lock").clone();
                let rel = match board.or(local.map(String::as_str)) {
                    Some(board) => self.release_for(board)?,
                    None => self.release()?,
                };
                // The space the system needs, for the split, as soon as its
                // release is read and before its root is downloaded.
                // What the screens say of it (its name, version and account)
                // with it. Not of a release another choice replaced since.
                if needed() {
                    let space = orchard_flow::Space::of(rel.minimum_bytes, rel.recommended_bytes);
                    // Read for a choice from orchard's list: said with that
                    // choice, so that one made meanwhile doesn't take it.
                    match chosen {
                        Some(system) => drop(self.events.send(Event::ReleaseOf { system, space, release: release_info(&rel) })),
                        None => {
                            let _ = self.events.send(Event::Space(space));
                            let _ = self.events.send(Event::Release(release_info(&rel)));
                        }
                    }
                }
                self.download(&rel.root_map)?;
                self.download(&rel.root).map(drop)
            }
            Asset::PlatformLayer => {
                let board = need_board()?;
                // orchard's build has the board's layer whatever the system
                // (and its channel): before one is chosen, from the build.
                if self.index().is_empty() {
                    let build = self.orchard_build(self.is_arm(board))?;
                    let platform = build.platforms.iter().find(|p| p.boards.iter().any(|b| b == board)).ok_or_else(|| {
                        Error::new(Code::NotFound, format!("Orchard {} does not cover {board} yet", build.name))
                    })?;
                    return self.download(&platform.layer).map(drop);
                }
                let rel = self.release_for(board)?;
                let platform = rel.platform_for(board).ok_or_else(|| {
                    Error::new(Code::NotFound, format!("{} {} does not cover {board} yet", rel.name, rel.version))
                })?;
                self.download(&platform.layer).map(drop)
            }
            // What the start in effect sends the board ([`chain_needs`]),
            // each by the function the start calls for it; then what every
            // route's payload holds of the release.
            Asset::Chain => {
                let start = *self.chain_start.lock().expect("chain lock");
                let (img3, two_stage) = match (start, board) {
                    (Some(orchard_flow::Start::Ibss), Some(board)) => {
                        let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
                        let chip = catalog.board_chip(&catalog.board(board)?)?;
                        (chip.image_format == "img3", orchard_boards::pack::two_stage(&chip))
                    }
                    _ => (false, false),
                };
                // Before a board is known nothing says which boot files: Pongo's.
                let start = start.filter(|_| board.is_some());
                for need in chain_needs(start, img3, two_stage) {
                    self.fetch_need(need, board)?;
                }
                if self.index().is_empty() {
                    return Ok(());
                }
                let rel = match board {
                    Some(board) => self.release_for(board)?,
                    None => self.release()?,
                };
                if let Some(board) = board {
                    if let Some(loader) = rel.m1n1_armv7_for(board) {
                        self.download(loader)?;
                    }
                    // The payload's logo (chain::payload_behind).
                    if let Some(logo) = &rel.logo {
                        self.download(logo)?;
                    }
                }
                self.download(rel.install_tools()?).map(drop)
            }
            Asset::Firmware => {
                let board = need_board()?;
                let out = self.firmware_dir(board);
                // Recipes read Apple's IPSWs: another maker's board without
                // one has the firmware its mediatek.toml names from its
                // maker's update, or none.
                let described = orchard_boards::catalog::Catalog::open(&self.data()?)?.board(board)?;
                if described.maker != "apple" && described.recipe(orchard_boards::catalog::Kind::Peripheral).is_err() {
                    let update = match described.mediatek() {
                        Ok(data) => data.firmware,
                        Err(e) if e.code == Code::NotFound => None,
                        Err(e) => return Err(e),
                    };
                    let files = match update {
                        Some(update) => {
                            let store = orchard_cache::store::Store::open(Some(&self.cache))?;
                            let mut say = |step: &str| orchard_cache::note!("fetch firmware: {step}");
                            crate::mediatek::firmware(&store, &update, &mut say)?
                        }
                        None => Vec::new(),
                    };
                    std::fs::create_dir_all(&out)?;
                    for (destination, bytes) in files {
                        let path = out.join(destination);
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(&path, bytes)?;
                    }
                    return Ok(());
                }
                // Every file the board's recipe names, or none: a step this
                // version lacks ends the install with what is missing,
                // instead of leaving the device without that firmware.
                let request = Request::Peripheral { skip_unsupported: false };
                let store = self.cache.join("store");
                firmware_build::build_heard(&self.data()?, Some(&store), board, &out, &request, &mut |done, parts| fetched(done as u64, parts as u64)).map(drop)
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
                            orchard_cache::note!("fetch tools: palera1n {}", release.rsplit('/').next().unwrap_or(release));
                            self.palera1n(pin, release)?;
                        }
                        Tool::Checkra1n => {
                            if let Some((pin, release)) = crate::flags::checkra1n_pin() {
                                orchard_cache::note!("fetch tools: checkra1n from {release}");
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
                let started = self.epochs.now();
                let rel = self.release_for(board)?;
                let layer = &rel
                    .platform_for(board)
                    .ok_or_else(|| Error::new(Code::NotFound, format!("{} does not cover {board} yet", rel.name)))?
                    .layer;
                let layer_bytes = std::fs::read(self.download(layer)?)?;
                // A layer built on this computer has no package: its files go in.
                let local = self.platform.as_ref().is_some_and(|p| p.layer.sha256 == layer.sha256);
                let orchard = self.orchard.lock().expect("orchard lock").clone();
                let release = match &orchard {
                    orchard_flow::Orchard::Version(tag) => Some(tag.trim_start_matches('v').to_owned()),
                    _ => None,
                };
                let dev = orchard == orchard_flow::Orchard::Dev;
                let resolved = if local { None } else { kernel_package::resolve(&rel.base, &layer_bytes, dev, release.as_deref())? };
                let found = match resolved {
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
                // Another system or orchard was chosen meanwhile: not its package.
                let mut kernel = self.kernel.lock().expect("kernel lock");
                let now = self.epochs.now();
                if (now.system, now.orchard) == (started.system, started.orchard) {
                    kernel.insert(board.to_owned(), found);
                }
                Ok(())
            }
            // What the ramdisk route's start reads ([`ramdisk_needs`]), by
            // the functions it calls itself (`ramdisk_access::start`).
            Asset::Ramdisk => {
                let _fetching = self.ramdisk_fetch.lock().expect("ramdisk fetch lock");
                let board = need_board()?;
                let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
                let chip = catalog.board_chip(&catalog.board(board)?)?;
                for need in ramdisk_needs(crate::ramdisk_access::through_pongo(&chip.soc)) {
                    self.fetch_need(need, Some(board))?;
                }
                Ok(())
            }
            Asset::Overlay => {
                let companion = self.companion()?;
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
    /// Fetches one thing a start reads, ahead of it, by the function the
    /// start itself calls: afterwards it is in the cache, where the start
    /// finds it. Nothing is built for a device and nothing is sent to one.
    fn fetch_need(&self, need: Need, board: Option<&str>) -> Result<()> {
        let need_board = || board.ok_or_else(|| Error::new(Code::NotFound, "no board known yet"));
        // Apple's files for the patched iBoot. What the data lacks for
        // them (no firmware named, a chain it can't plan) is the start's
        // to say, with its own words: only the network's trouble is this
        // fetch's.
        let iboot = |also: Option<&str>| -> Result<()> {
            let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
            let entry = catalog.board(need_board()?)?;
            let store = orchard_cache::store::Store::open(Some(&self.cache))?;
            let fetched = orchard_boards::boot_firmware::Plan::new(&catalog, &entry, Some("iboot")).and_then(|plan| {
                plan.fetch(&entry, &store, None, &still_needed())?;
                also.map_or(Ok(()), |name| plan.input(&entry, &store, name).map(drop))
            });
            match fetched {
                Err(e) if !matches!(e.code, Code::Network | Code::Io | Code::Timeout) => {
                    orchard_cache::note!("fetch ahead: the boot files of {}: {e} (left to the start)", entry.name);
                    Ok(())
                }
                other => other,
            }
        };
        match need {
            Need::Pongo => self.pongo_image().map(drop),
            Need::M1n1 => self.download(&self.orchard_tools()?.m1n1).map(drop),
            // One given for the run (--m1n1) is taken in its place.
            Need::M1n1Macho if self.m1n1.is_some() => Ok(()),
            Need::M1n1Macho => self.orchard_file(M1N1_MACHO).map(drop),
            Need::MonitorStub => self.orchard_file(MONITOR_STUB).map(drop),
            Need::Iboot => iboot(None),
            Need::Img3DeviceTree => iboot(Some("DeviceTree")),
            Need::RamdiskPrograms => {
                let files = self.ramdisk.lock().expect("ramdisk lock").1.clone();
                match self.ramdisk_arm32()? {
                    Some(_) => self.ramdisk_program_arm32(files.as_deref()).map(drop),
                    None => self.ramdisk_programs(files.as_deref()).map(drop),
                }
            }
            // Which one: the model's newest, as the start looks it up.
            Need::RestoreSystem => {
                let device = self.ramdisk_device.lock().expect("ramdisk device lock").clone().ok_or_else(|| Error::new(Code::NotFound, "no device known yet"))?;
                let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
                let entry = catalog.board(&device.board)?;
                let store = orchard_cache::store::Store::open(Some(&self.cache))?;
                // A 32-bit board's is its own firmware's, which its patched
                // iBoot is from too.
                if catalog.board_chip(&entry)?.image_format == "img3" {
                    orchard_cache::note!("fetch ahead: Apple's restore system of the {}'s firmware", entry.name);
                    return orchard_cache::http::while_needed(still_needed(), || orchard_boards::boot_firmware::Plan::new(&catalog, &entry, Some("iboot"))?.fetch_restore32(&entry, &store));
                }
                let restore = crate::ramdisk_access::firmware(&catalog, &device)?;
                orchard_cache::note!("fetch ahead: Apple's restore system of iOS {} ({})", restore.version, restore.build);
                orchard_boards::ramdisk::fetch_url_while(&store, &entry, &restore.url, &mut fetched, &still_needed()).map(drop)
            }
            Need::KernelPatcher => {
                let files = self.ramdisk.lock().expect("ramdisk lock").1.clone();
                match files.map(|dir| dir.join("kpf.bin")).filter(|path| path.exists()) {
                    Some(_) => Ok(()),
                    None => self.pongo_kernel_patcher().map(drop),
                }
            }
        }
    }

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
    pub fn with_disk_file(self, disk: crate::disk_file::DiskFile) -> Executor {
        self.use_disk_file(disk);
        self
    }

    /// From here on the install goes into this disk file (the flow's
    /// `Effect::UseDiskFile`): what starts or opens an install system after
    /// this does it for the file. One named before stays.
    pub fn use_disk_file(&self, disk: crate::disk_file::DiskFile) {
        self.disk_file.lock().expect("disk file lock").get_or_insert(disk);
    }

    pub fn disk_file(&self) -> Option<crate::disk_file::DiskFile> {
        self.disk_file.lock().expect("disk file lock").clone()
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

    /// Installs these install tools instead of the chosen Orchard's on a
    /// board of the root architecture they are for (`arm`: the 32-bit one).
    /// The file is checked like a download.
    pub fn with_install_tools(mut self, arm: bool, tools: release::Receipt) -> Executor {
        self.install_tools = Some((arm, tools));
        self
    }

    /// Whether `board` can take the install tools given for this run: made
    /// for one root architecture, they never let a device of the other one
    /// fall back to the published tools.
    pub fn check_install_tools(&self, board: &str) -> Result<()> {
        match &self.install_tools {
            Some((arm, _)) if *arm != self.is_arm(board) => {
                let (made, other) = if *arm { ("32-bit", "64-bit") } else { ("64-bit", "32-bit") };
                Err(Error::new(Code::InvalidInput, format!(
                    "the install tools made here are for {made} boards and {board} is a {other} one: name its board with --device"
                )))
            }
            _ => Ok(()),
        }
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

    /// The boot route for `board`: the one asked for, which must work on it,
    /// else the first in the data that does (ibss, where the board has its
    /// iBoot firmware). Board data from before
    /// routes.toml has palera1n, the one route there was then.
    pub fn boot_route(&self, board: &str) -> Result<orchard_boards::routes::Route> {
        use orchard_boards::routes::{self, Kind};
        let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
        if !routes::present(&catalog) && self.boot.is_none() && crate::flags::chosen_boot().is_none() {
            return Ok(routes::Route { name: "palera1n".into(), kind: Kind::Boot, ends: Some("m1n1".into()), named: false, fits: Vec::new(), source: String::new() });
        }
        let board = catalog.board(board)?;
        let chip = catalog.board_chip(&board)?;
        // The window's Options, else what the run was started with.
        let asked = crate::flags::chosen_boot().or_else(|| self.boot.clone());
        routes::read(&catalog)?.pick_on(Kind::Boot, &chip, &board, None, asked.as_deref()).cloned()
    }

    /// Fails when a boot route was asked for that the data does not have.
    pub fn check_boot(&self) -> Result<()> {
        use orchard_boards::routes::{self, Kind};
        let Some(asked) = &self.boot else { return Ok(()) };
        let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
        routes::read(&catalog)?.named(Kind::Boot, asked).map(|_| ())
    }

    /// orchard's cache directory.
    pub fn cache(&self) -> &Path {
        &self.cache
    }

    /// The kernel patcher of orchard's Pongo build, a Pongo module: the
    /// ramdisk route sends it itself, where palera1n sends its own.
    pub fn pongo_kernel_patcher(&self) -> Result<Vec<u8>> {
        // Published beside Pongo (orchard boot/quiet/README.md), by the chosen Orchard.
        let path = self.orchard_file("pongo-kpf.bin").map_err(|e| e.hint("an Orchard build from before the ramdisk route has no kernel patcher; a folder with kpf.bin does too (--ramdisk-files)"))?;
        std::fs::read(&path).map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))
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

    /// Takes another Orchard (the Options' "Orchard version"): what was read
    /// for the one before (its build, the release's platforms, the tools,
    /// the board data, the kernel packages) is read again for this one.
    pub fn set_orchard(&self, orchard: &orchard_flow::Orchard) {
        let mut current = self.orchard.lock().expect("orchard lock");
        if *current == *orchard {
            return;
        }
        orchard_cache::note!("orchard: {}", orchard.name());
        *current = orchard.clone();
        self.epochs.orchard.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.builds.lock().expect("builds lock").clear();
        self.release.forget();
        self.release_arm.forget();
        self.tools.forget();
        self.data.forget();
        self.kernel.lock().expect("kernel lock").clear();
    }

    /// One more file of the chosen Orchard's build (the iBSS route's m1n1),
    /// checked against the build's SHA256SUMS.
    pub fn orchard_file(&self, name: &str) -> Result<PathBuf> {
        let mut orchard = self.orchard.lock().expect("orchard lock").clone();
        // The launcher's: of the build its tools here are from, not asked again.
        if self.index().is_empty() && orchard == orchard_flow::Orchard::Dev {
            orchard = orchard_flow::Orchard::Version(self.orchard_tools()?.build);
        }
        self.download(&crate::channel::published(&self.cache, &orchard, name)?)
    }

    /// The chosen Orchard's build for the boards of one architecture, read once.
    pub fn orchard_build(&self, arm: bool) -> Result<crate::channel::Build> {
        if let Some(b) = self.builds.lock().expect("builds lock").get(&arm) {
            return Ok(b.clone());
        }
        let orchard = self.orchard.lock().expect("orchard lock").clone();
        let b = crate::channel::build(&self.cache, &orchard, arm)?;
        orchard_cache::note!("orchard: {} from {}", orchard.name(), b.base);
        // Read for an orchard that was replaced meanwhile: not the new one's.
        let current = self.orchard.lock().expect("orchard lock");
        if *current == orchard {
            self.builds.lock().expect("builds lock").insert(arm, b.clone());
        }
        Ok(b)
    }

    /// Orchard's tools (Pongo, m1n1, board data) from the chosen Orchard:
    /// the installer's from its build, the launcher's the set kept here
    /// (the newest is fetched in the background for the next start; waited
    /// for only where no whole set is here); looked up once per run.
    pub fn orchard_tools(&self) -> Result<crate::orchard_tools::Tools> {
        self.tools.get(|| self.read_tools())
    }

    fn read_tools(&self) -> Result<crate::orchard_tools::Tools> {
        Ok(if self.index().is_empty() {
            let orchard = self.orchard.lock().expect("orchard lock").clone();
            let fetcher = self.clone();
            crate::orchard_tools::current(&self.cache, &orchard, |r| self.has(r), move |r| fetcher.download(r))?
        } else {
            let b = self.orchard_build(false)?;
            let missing = |what: &str| Error::new(Code::NotFound, format!("Orchard {} has no {what}", b.name));
            crate::orchard_tools::Tools {
                pongo: b.pongo.clone().ok_or_else(|| missing("Pongo"))?,
                m1n1: b.m1n1.clone().ok_or_else(|| missing("m1n1"))?,
                board_data: b.board_data.clone(),
                build: b.name.clone(),
            }
        })
    }

    /// Fetches the newest build's tools now (`orchard data update`).
    pub fn update_tools(&self) -> Result<crate::orchard_tools::Tools> {
        let orchard = self.orchard.lock().expect("orchard lock").clone();
        crate::orchard_tools::latest(&self.cache, &orchard, |r| self.download(r))
    }

    /// Whether the file is in the cache (or, board data, unpacked there).
    fn has(&self, receipt: &Receipt) -> bool {
        std::fs::metadata(self.cache.join("files").join(&receipt.sha256)).is_ok_and(|m| m.len() == receipt.bytes)
            || self.cache.join("board-data").join(&receipt.sha256).join(BOARD_DATA_COMPLETE).is_file()
    }

    /// Uses a companion built into a directory (see `overlay::Companion::from_dir`).
    pub fn with_companion(mut self, dir: &Path) -> Executor {
        self.companion = Some(dir.to_owned());
        self
    }

    /// The companion built into a directory that is taken: the one given,
    /// else in a build without a pin the checkout's.
    fn companion_dir(&self) -> Option<PathBuf> {
        self.companion.clone().or_else(crate::companion_asset::checkout)
    }

    /// The iPad companion's archive (a tar, see [`crate::companion_asset`]):
    /// from the directory given, else the pinned one, downloaded into the
    /// cache once and checked against its checksum.
    pub fn companion_archive(&self) -> Result<Vec<u8>> {
        if let Some(dir) = self.companion_dir() {
            return crate::companion_asset::archive_of_dir(&dir);
        }
        let pin = crate::companion_asset::pinned().ok_or_else(crate::companion_asset::missing)?;
        let file = self.download(&pin.receipt())?;
        crate::companion_asset::unpack(&std::fs::read(&file)?)
    }

    /// The ramdisk route's starter and full program ([`crate::ramdisk_asset`]):
    /// from the folder given, else the pinned ones, downloaded into the cache
    /// once and checked against their checksum, else the checkout's.
    pub fn ramdisk_programs(&self, dir: Option<&Path>) -> Result<(Vec<u8>, Vec<u8>)> {
        use crate::ramdisk_asset as asset;
        if let Some(dir) = dir.map(Path::to_owned).or_else(asset::checkout) {
            return asset::from_dir(&dir);
        }
        let pin = asset::pinned().ok_or_else(asset::missing)?;
        let file = self.download(&pin.receipt())?;
        asset::from_archive(&crate::companion_asset::unpack(&std::fs::read(&file)?)?)
    }

    /// The ramdisk route's program for the 32-bit chips, found as
    /// [`Executor::ramdisk_programs`] finds the others.
    pub fn ramdisk_program_arm32(&self, dir: Option<&Path>) -> Result<Vec<u8>> {
        use crate::ramdisk_asset as asset;
        if let Some(dir) = dir.map(Path::to_owned).or_else(asset::checkout_arm32) {
            return asset::arm32_from_dir(&dir);
        }
        let pin = asset::pinned().ok_or_else(asset::missing)?;
        let file = self.download(&pin.receipt())?;
        asset::arm32_from_archive(&crate::companion_asset::unpack(&std::fs::read(&file)?)?)
    }

    /// The ramdisk route's device where its chip is a 32-bit one.
    fn ramdisk_arm32(&self) -> Result<Option<orchard_flow::Device>> {
        let Some(device) = self.ramdisk_device.lock().expect("ramdisk device lock").clone() else { return Ok(None) };
        let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
        let chip = catalog.board_chip(&catalog.board(&device.board)?)?;
        Ok((chip.image_format == "img3").then_some(device))
    }

    /// The iPad companion, as [`Executor::companion_archive`] finds it.
    pub fn companion(&self) -> Result<crate::overlay::Companion> {
        match self.companion_dir() {
            Some(dir) => crate::overlay::Companion::from_dir(&dir),
            None => crate::overlay::Companion::from_archive(&self.companion_archive()?),
        }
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

    /// The kernel package this run resolved for the board, if it resolved
    /// one: what an install put on the device, for its record. Never fetches.
    pub fn resolved_kernel_package(&self, board: &str) -> Option<Package> {
        self.kernel.lock().expect("kernel lock").get(board).cloned().flatten().map(|(pkg, _)| pkg)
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
        self.data.get(|| self.read_data())
    }

    fn read_data(&self) -> Result<PathBuf> {
        Ok(match &self.explicit_data {
            Some(dir) => dir.clone(),
            None => {
                let built_on = match self.index().is_empty() {
                    true => None,
                    false => self.release()?.board_data,
                };
                let receipt = match built_on {
                    Some(receipt) => receipt,
                    None => {
                        if !self.index().is_empty() {
                            orchard_cache::note!("board data: the release names no orchard release it was built on; using orchard's newest");
                        }
                        self.orchard_tools()?.board_data
                    }
                };
                orchard_cache::note!("board data: {}", receipt.url);
                self.board_data(&receipt)?
            }
        })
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
        let b = orchard_boards::catalog::Catalog::open(&self.data()?)?.board(board)?;
        b.dtb.ok_or_else(|| Error::new(Code::NotFound, format!("{board} names no device tree")))
    }

    /// The phone's own files the board's recipe lists (its `unit` section),
    /// which the install copies from the phone itself.
    pub fn unit_firmware(&self, board: &str) -> Result<Option<orchard_boards::unit_firmware::Unit>> {
        orchard_boards::catalog::Catalog::open(&self.data()?)?.board(board)?.unit_firmware()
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

    /// The release index to install from.
    pub fn with_index(self, url: &str) -> Executor {
        *self.index.lock().expect("index lock") = url.to_owned();
        self
    }

    /// Where the release index is, as set (empty: no system chosen yet).
    pub fn index(&self) -> String {
        self.index.lock().expect("index lock").clone()
    }

    /// The system the user chose: its release from now on, and everything
    /// read from the one before forgotten (shared by every clone).
    pub fn set_system(&self, repository: &str, tags: Option<&str>, channel: orchard_flow::Channel) {
        let index = crate::distributions::index_ref(repository, tags, channel);
        let mut slot = self.index.lock().expect("index lock");
        if *slot == index {
            return;
        }
        *slot = index;
        drop(slot);
        self.epochs.system.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.release.forget();
        self.release_arm.forget();
        self.kernel.lock().expect("kernel lock").clear();
        self.tools.forget();
        self.data.forget();
    }

    /// A test's release for the 32-bit boards, as if it had been read.
    #[cfg(test)]
    pub(crate) fn set_release_arm(&self, release: Release) {
        self.release_arm.set(release);
    }

    /// Installs a local release build instead of the published one: its
    /// directory (with `index.toml`), or its `index.toml`. Files are read
    /// where they are and checked like downloads.
    pub fn with_local_release(self, path: &Path) -> Result<Executor> {
        let path = std::fs::canonicalize(path).map_err(|e| Error::from(e).context(path.display()))?;
        let index = if path.is_dir() { path.join("index.toml") } else { path };
        *self.index.lock().expect("index lock") = format!("file://{}", index.display());
        Ok(self)
    }

    /// Whether this run reads a release (a stamp, --index or a local build).
    pub fn has_index(&self) -> bool {
        !self.index().is_empty()
    }

    /// The current release, read once from the index.
    pub fn release(&self) -> Result<Release> {
        self.load_release(false)
    }

    /// The release for `board`: a release has one root, and so one manifest,
    /// per architecture, and a 32-bit board takes the 32-bit one.
    pub fn release_for(&self, board: &str) -> Result<Release> {
        self.load_release(self.is_arm(board))
    }

    /// Whether a board's chip is one of the 32-bit ones.
    pub fn is_arm(&self, board: &str) -> bool {
        let read = || -> Result<bool> {
            let catalog = orchard_boards::catalog::Catalog::open(&self.data()?)?;
            let board = catalog.board(board)?;
            Ok(catalog.chip(board.chip)?.architecture == "arm")
        };
        read().unwrap_or(false)
    }

    fn load_release(&self, arm: bool) -> Result<Release> {
        if arm { &self.release_arm } else { &self.release }.get(|| self.read_release(arm))
    }

    fn read_release(&self, arm: bool) -> Result<Release> {
        let index_ref = self.index();
        // In a demo the release is the demo's own, for the system that was
        // chosen from its list: the facts its flow shows, with nothing
        // read from the network and nothing written to the cache.
        #[cfg(debug_assertions)]
        if self.plays_demo() {
            // (Read once, in the time a manifest takes: a program that
            // reads it before it looks for the device finds the demo's
            // device on USB by then, as the approved recordings have it.)
            std::thread::sleep(crate::demo::RELEASE_READ);
            return Ok(crate::demo::release(&index_ref, arm));
        }
        if index_ref.is_empty() {
            return Err(Error::new(Code::InvalidInput, "no system is chosen to install"));
        }
        // A system of orchard's list: its channel's index, looked up now.
        let at = crate::distributions::resolve(&index_ref)?;
        let index = match at.strip_prefix("file://") {
            Some(path) => std::fs::read(path).map_err(|e| Error::from(e).context(path))?,
            None => {
                let mut http = Http::probe(&at, TIMEOUT)?;
                let size = http.size() as usize;
                http.fetch(0, size)?
            }
        };
        let text = String::from_utf8(index).map_err(|_| Error::new(Code::Format, "index is not UTF-8"))?;
        // A release's manifest given itself is read as it is; an index pins
        // the one to read.
        let mut rel = if release::is_release(&text) {
            release::parse_release(&text, release::base_of(&at))?
        } else {
            // A 32-bit board takes the index's 32-bit entry, or the one
            // release of an index without it when that is a 32-bit one.
            let (manifest, check_armv7) = match arm {
                true => release::parse_index_arm(&text, release::base_of(&at))?,
                false => (release::parse_index(&text, release::base_of(&at))?, false),
            };
            let bytes = get(&manifest)?;
            let text = String::from_utf8(bytes).map_err(|_| Error::new(Code::Format, "release is not UTF-8"))?;
            let rel = release::parse_release(&text, release::base_of(&manifest.url))?;
            if check_armv7 && !rel.is_armv7(|board| self.is_arm(board)) {
                return Err(release::no_armv7());
            }
            rel
        };
        // Everything but the root from the chosen Orchard's build (the
        // platforms' layers, the install tools, the board data, the
        // loaders), so they fit each other and the device gets that Orchard.
        // A local release build that carries its own installs as it was built.
        let carries_own = at.starts_with("file://") && !rel.platforms.is_empty() && rel.install_tools.is_some();
        if !carries_own {
            let build = self.orchard_build(arm)?;
            rel.platforms = build.platforms;
            rel.install_tools = Some(build.install_tools);
            rel.board_data = Some(build.board_data);
            rel.pongo = build.pongo.or(rel.pongo);
            rel.m1n1 = build.m1n1.or(rel.m1n1);
        }
        if let Some(platform) = &self.platform {
            rel.set_platform(platform.clone());
        }
        // A root for some boards is never written to another: its platforms
        // cover no other board.
        if !rel.boards.is_empty() {
            for platform in &mut rel.platforms {
                platform.boards.retain(|b| rel.boards.contains(b));
            }
        }
        // Asked for, they win over a release's own too.
        if let Some((_, tools)) = self.install_tools.as_ref().filter(|(for_arm, _)| *for_arm == arm) {
            rel.install_tools = Some(tools.clone());
        }
        Ok(rel)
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
        let gate = self.downloads.lock().expect("downloads lock").entry(receipt.sha256.clone()).or_default().clone();
        let pin = orchard_cache::pinned::Pin { url: &receipt.url, bytes: receipt.bytes, sha256: &receipt.sha256 };
        let got = loop {
            // The root waits its turn while what a start needs is fetched
            // ([`Gate`]); not with the file's lock held.
            WAITS_AT.with(|at| at.borrow().as_ref().map(|gate| gate.wait(&needed)));
            let _one_at_a_time = gate.lock().expect("download lock");
            // A newer choice no longer needs it: what came so far stays.
            // What an earlier run got of it is kept and added to; the SHA-256
            // over the whole file decides at the end, as for a fresh download.
            // One that does not match is fetched once more before it counts as
            // a file that can't be used (orchard_cache::pinned).
            // Several ranges at once; the asset's percent counts them all.
            fetched(0, receipt.bytes);
            let go = || needed() && !paused();
            match orchard_cache::pinned::fetch(&pin, &dir, TIMEOUT, &mut |done| fetched(done, receipt.bytes), &go, &|line| orchard_cache::note!("{line}"))? {
                Some(got) => break got,
                // Stopped for its turn, not for good: on from what came,
                // once the urgent files are here. No failure is counted.
                None if needed() => orchard_cache::note!("download {}: waits while what the start needs is fetched", receipt.url.rsplit('/').next().unwrap_or(&receipt.url)),
                None => return Err(Error::new(Code::Io, "stopped: no longer needed")),
            }
        };
        if got.fetched > 0 {
            orchard_cache::note!("{}", download_timing(&receipt.url, got.fetched, got.kept, got.took));
            // What older releases left goes, least recently used first, so
            // the cache keeps its limit (what this run holds stays).
            orchard_cache::downloads::keep_within(&self.cache, &|line| orchard_cache::note!("{line}"));
        }
        Ok(got.path)
    }
}

impl Executor {
    /// Gets as much of `receipt` as comes while `needed` says so; what came
    /// is kept, and [`Executor::download`] goes on from there.
    pub fn download_ahead(&self, receipt: &Receipt, needed: &dyn Fn() -> bool) -> Result<()> {
        if receipt.url.starts_with("file://") {
            return Ok(());
        }
        let pin = orchard_cache::pinned::Pin { url: &receipt.url, bytes: receipt.bytes, sha256: &receipt.sha256 };
        let got = orchard_cache::pinned::fetch(&pin, &self.cache.join("files"), TIMEOUT, &mut |_| {}, needed, &|line| orchard_cache::note!("{line}"))?;
        if got.is_some_and(|got| got.fetched > 0) {
            orchard_cache::downloads::keep_within(&self.cache, &|line| orchard_cache::note!("{line}"));
        }
        Ok(())
    }
}

/// How long a download took, for the run log: the file's name, what came
/// over the network and at what rate, and what an earlier run had kept.
fn download_timing(url: &str, fetched: u64, kept: u64, took: Duration) -> String {
    let name = url.rsplit('/').next().unwrap_or(url);
    let (mb, secs) = (fetched as f64 / 1e6, took.as_secs_f64());
    let kept = if kept > 0 { format!(", {:.1} MB kept from before", kept as f64 / 1e6) } else { String::new() };
    format!("timing: download {name}: {mb:.1} MB in {secs:.1} s ({:.1} MB/s){kept}", mb / secs.max(0.001))
}

thread_local! {
    /// The asset this thread fetches, for [`fetched`].
    static FETCHING: std::cell::Cell<Option<Asset>> = const { std::cell::Cell::new(None) };
}

/// How far each asset's fetch is: what is in, of how much. An asset of
/// several files counts the one it is at.
static PROGRESS: std::sync::Mutex<Vec<(Asset, u64, u64)>> = std::sync::Mutex::new(Vec::new());

/// Notes how far the asset this thread fetches is. A download outside an
/// asset's fetch counts for none.
fn fetched(done: u64, total: u64) {
    let Some(asset) = FETCHING.with(|f| f.get()) else { return };
    let mut progress = PROGRESS.lock().expect("progress lock");
    progress.retain(|(known, ..)| *known != asset);
    progress.push((asset, done, total));
}

/// How far ASSET's fetch is, in percent. Never 100: until the asset is
/// ready there is something left to do, if only the check of the file.
pub fn fetch_percent(asset: Asset) -> u8 {
    let progress = PROGRESS.lock().expect("progress lock");
    match progress.iter().find(|(known, ..)| *known == asset) {
        Some((_, done, total)) if *total > 0 => (done * 100 / total).min(99) as u8,
        _ => 0,
    }
}

/// The parts of a board data archive that are board data.
const BOARD_DATA: &[&str] = &["devices/", "chips/", "platforms/", "features.toml", "routes.toml"];
/// Marks an unpacked copy as whole. Its name changes with what is kept, so
/// a copy from before `routes.toml` was kept is unpacked again.
pub const BOARD_DATA_COMPLETE: &str = ".complete-2";

/// The board data an install or start unpacked last into `cache`, with no
/// network: what a listing names devices by (`orchard devices`).
pub fn newest_board_data(cache: &Path) -> Option<PathBuf> {
    let complete = |dir: &Path| std::fs::metadata(dir.join(BOARD_DATA_COMPLETE)).and_then(|m| m.modified()).ok();
    std::fs::read_dir(cache.join("board-data"))
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|dir| complete(&dir).map(|at| (at, dir)))
        .max_by_key(|(at, _)| *at)
        .map(|(_, dir)| dir)
}

/// Unpacks a board data archive (tar.gz) into `dir`: only board data, only
/// plain relative paths.
pub fn unpack_board_data(archive: &[u8], dir: &Path) -> Result<()> {
    use std::io::Read;
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(archive).take(256 << 20).read_to_end(&mut tar)?;
    let files = orchard_formats::tar::read(&tar)?.files;
    let mut kept = 0;
    for file in files {
        let path = file.path.trim_start_matches("./");
        let plain = !path.is_empty() && path.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
        if !plain || !BOARD_DATA.iter().any(|k| path == k.trim_end_matches('/') || path.starts_with(k)) {
            continue;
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

/// A small pinned file, read into memory and checked.
fn get(receipt: &Receipt) -> Result<Vec<u8>> {
    if let Some(path) = receipt.url.strip_prefix("file://") {
        return Ok(std::fs::read(verify_local(Path::new(path), receipt)?)?);
    }
    let bytes = Http::new(&receipt.url, receipt.bytes, TIMEOUT)?.fetch(0, receipt.bytes as usize)?;
    let actual = hex(&Sha256::digest(&bytes));
    if actual != receipt.sha256 {
        return Err(Error::new(Code::Format, format!("SHA-256 is {actual}, expected {}", receipt.sha256)).context(&receipt.url));
    }
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::tar::{write, Entry};

    fn gz(entries: &[Entry]) -> Vec<u8> {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&write(entries).unwrap()).unwrap();
        z.finish().unwrap()
    }

    /// Another choice never waits for what is still read for the one before
    /// it (the driver makes it, and every answer waits behind it), and is
    /// never handed that.
    #[test]
    fn another_choice_does_not_wait_for_the_reader_of_the_one_before() {
        let once = Arc::new(ReadOnce::<u32>::default());
        let (began, begins) = std::sync::mpsc::channel();
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let reader = {
            let once = once.clone();
            std::thread::spawn(move || {
                once.get(|| {
                    began.send(()).unwrap();
                    goes.recv().unwrap();
                    Ok(1)
                })
            })
        };
        begins.recv().unwrap();
        // (Would hang here if it waited: the reader goes on only after it.)
        once.forget();
        go.send(()).unwrap();
        assert_eq!(reader.join().unwrap().unwrap(), 1);
        assert_eq!(once.get(|| Ok(2)).unwrap(), 2);
        assert_eq!(once.get(|| panic!("read twice")).unwrap(), 2);
    }

    #[test]
    fn a_download_logs_its_size_time_and_rate() {
        let url = "https://github.com/OrchardLinux/omarchy-a/releases/download/dev-1/root.blocks.zst";
        assert_eq!(download_timing(url, 1_175_900_000, 0, Duration::from_secs(50)),
                   "timing: download root.blocks.zst: 1175.9 MB in 50.0 s (23.5 MB/s)");
        assert_eq!(download_timing(url, 100_000_000, 20_000_000, Duration::from_secs(10)),
                   "timing: download root.blocks.zst: 100.0 MB in 10.0 s (10.0 MB/s), 20.0 MB kept from before");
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

    #[test]
    fn local_install_tools_replace_the_releases_for_their_architecture_only() {
        let dir = std::env::temp_dir().join(format!("local-tools-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        // A local release that carries its own install tools.
        let manifest = format!(
            "schema = 2\nkind = \"orchard.install\"\nname = \"Distro\"\nversion = \"1\"\n[root]\n{}[root.map]\n{}[install_tools]\n{}\
             [platforms.wide]\nboards = [\"aa1\"]\n[platforms.wide.layer]\n{}",
            entry("root"),
            entry("map"),
            entry("install-tools.tar.gz"),
            entry("platform-wide.tar.gz")
        );
        std::fs::write(dir.join("release.toml"), manifest).unwrap();
        let file = dir.join("install-tools.tar.gz");
        std::fs::write(&file, b"tools made here").unwrap();
        let ours = Receipt { url: format!("file://{}", file.display()), bytes: 15, sha256: hex(&Sha256::digest(b"tools made here")), expanded_bytes: None };
        let executor = || {
            let (events, _) = std::sync::mpsc::channel();
            Executor::new(Some(&dir), &dir.join("cache"), events).with_local_release(&dir.join("release.toml")).unwrap()
        };
        let published = executor().release().unwrap().install_tools.unwrap();
        assert!(published.url.starts_with("https://"));
        // The 64-bit root's release takes them in place of its own …
        let me = executor().with_install_tools(false, ours.clone());
        let tools = me.release().unwrap().install_tools.unwrap();
        assert_eq!(tools, ours);
        assert_eq!(me.download(&tools).unwrap(), file);
        // … but not the 32-bit root's tools.
        assert_eq!(executor().with_install_tools(true, ours.clone()).release().unwrap().install_tools.unwrap(), published);
        // A device of the other architecture is refused, not given the published ones.
        // (Without board data every board counts as a 64-bit one.)
        assert!(me.check_install_tools("aa1").is_ok());
        assert!(executor().check_install_tools("aa1").is_ok());
        let error = executor().with_install_tools(true, ours).check_install_tools("aa1").unwrap_err();
        assert!(error.message.contains("made here are for 32-bit boards"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 32-bit board installs the `[releases.armv7]` root of an index with
    /// two, and the one root of an index without it only when that root is
    /// a 32-bit one.
    #[test]
    fn a_32_bit_board_takes_a_32_bit_root_from_either_index_shape() {
        let dir = std::env::temp_dir().join(format!("armv7-index-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        let manifest = |file: &str, architecture: &str| -> String {
            let text = format!(
                "schema = 2\nkind = \"orchard.install\"\nname = \"Distro\"\nversion = \"{architecture}\"\narchitecture = \"{architecture}\"\n\
                 [root]\n{}[root.map]\n{}[install_tools]\n{}[platforms.p]\nboards = [\"aa1\"]\n[platforms.p.layer]\n{}",
                entry("root"),
                entry("map"),
                entry("tools"),
                entry("layer")
            );
            std::fs::write(dir.join(file), &text).unwrap();
            format!("file = \"{file}\"\nbytes = {}\nsha256 = \"{}\"\n", text.len(), hex(&Sha256::digest(text.as_bytes())))
        };
        let index = |name: &str, body: String| {
            std::fs::write(dir.join(name), format!("schema = 2\nkind = \"orchard.index\"\n{body}")).unwrap();
            let (events, _) = std::sync::mpsc::channel();
            Executor::new(Some(&dir), &dir.join("cache"), events).with_local_release(&dir.join(name)).unwrap()
        };
        let (wide, narrow) = (manifest("release.toml", "aarch64"), manifest("release-armv7.toml", "armv7"));
        let dual = index("dual.toml", format!("[release]\n{wide}[releases.armv7]\n{narrow}"));
        assert_eq!(dual.load_release(true).unwrap().version, "armv7");
        assert_eq!(dual.load_release(false).unwrap().version, "aarch64");
        let single = index("armv7.toml", format!("[release]\n{narrow}"));
        assert_eq!(single.load_release(true).unwrap().version, "armv7");
        let wrong = index("aarch64.toml", format!("[release]\n{wide}"));
        assert_eq!(wrong.load_release(true).unwrap_err().to_string(), release::NO_ARMV7);
        assert_eq!(wrong.load_release(false).unwrap().version, "aarch64");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The root fetched on a guess before the device was known (the 64-bit
    /// one) while the device turns out to take the other: the Fire TV
    /// Stick found running its install system right after the start
    /// (2026-12-23-165326-cli-tank.log: Fetch(RootImage), then the stick,
    /// "fetch RootImage: stopped, no longer needed", and the install waited
    /// for it for good). The device's root is fetched in its place and
    /// reported; nothing is left that the flow waits for in vain.
    #[test]
    fn a_root_guessed_for_the_other_architecture_is_fetched_again_for_the_device() {
        let Ok(data) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let dir = std::env::temp_dir().join(format!("root-arch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, body: &[u8]| {
            std::fs::write(dir.join(name), body).unwrap();
            format!("url = \"file://{}\"\nbytes = {}\nsha256 = \"{}\"\n", dir.join(name).display(), body.len(), hex(&Sha256::digest(body)))
        };
        let dummy = |name: &str| format!("url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n", "0".repeat(64));
        let manifest = |name: &str, architecture: &str| -> String {
            let text = format!(
                "schema = 2\nkind = \"orchard.install\"\nname = \"Distro\"\nversion = \"{architecture}\"\narchitecture = \"{architecture}\"\n\
                 [root]\n{}[root.map]\n{}[install_tools]\n{}[platforms.p]\nboards = [\"tank\"]\n[platforms.p.layer]\n{}",
                file(&format!("root-{architecture}"), architecture.as_bytes()),
                file(&format!("map-{architecture}"), b"{}"),
                dummy("tools"),
                dummy("layer")
            );
            std::fs::write(dir.join(name), &text).unwrap();
            format!("file = \"{name}\"\nbytes = {}\nsha256 = \"{}\"\n", text.len(), hex(&Sha256::digest(text.as_bytes())))
        };
        let (wide, narrow) = (manifest("release.toml", "aarch64"), manifest("release-armv7.toml", "armv7"));
        std::fs::write(dir.join("index.toml"), format!("schema = 2\nkind = \"orchard.index\"\n[release]\n{wide}[releases.armv7]\n{narrow}")).unwrap();
        let (events, heard) = std::sync::mpsc::channel();
        let me = Executor::new(Some(Path::new(&data)), &dir.join("cache"), events).with_local_release(&dir.join("index.toml")).unwrap();
        assert!(me.is_arm("tank"), "the Fire TV Stick takes the 32-bit root");
        // The stick came while the guess (no board) was on its way.
        me.root_arch.store(2, std::sync::atomic::Ordering::SeqCst);
        *me.root_board.lock().unwrap() = Some("tank".into());
        me.run(&Effect::Fetch(Asset::RootImage), None);
        let ready = loop {
            match heard.recv_timeout(std::time::Duration::from_secs(20)) {
                Ok(Event::Space(_)) => continue,
                Ok(Event::Release(release)) => {
                    assert_eq!((release.name.as_str(), release.version.as_str()), ("Distro", "armv7"), "the device's release, not the guess's");
                    continue;
                }
                other => break other,
            }
        };
        assert!(matches!(ready, Ok(Event::AssetReady(Asset::RootImage))), "{ready:?}");
        assert!(me.verified.lock().unwrap().contains_key(&dir.join("root-armv7")), "the 32-bit root");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The gate alone: the root's download waits while anything a start
    /// needs is fetched, goes on when the last of it is here, and never
    /// waits for a file nobody needs any more.
    #[test]
    fn a_bulk_download_waits_while_an_urgent_one_runs() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let gate = Arc::new(Gate::default());
        assert!(!gate.busy());
        // Nothing urgent: no wait at all.
        gate.wait(&|| true);
        let (tools, kernel) = (gate.enter(), gate.enter());
        assert!(gate.busy());
        let through = Arc::new(AtomicBool::new(false));
        let waiter = {
            let (gate, through) = (gate.clone(), through.clone());
            std::thread::spawn(move || {
                gate.wait(&|| true);
                through.store(true, SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(250));
        assert!(!through.load(SeqCst), "it waits while both are fetched");
        drop(tools);
        std::thread::sleep(Duration::from_millis(250));
        assert!(!through.load(SeqCst), "and while one still is");
        drop(kernel);
        waiter.join().unwrap();
        assert!(through.load(SeqCst) && !gate.busy());
        // A root another choice replaced doesn't wait for anyone.
        let _urgent = gate.enter();
        gate.wait(&|| false);
        // Which assets hold it back, and which one waits: the root alone
        // (the firmware and the kernel package download beside the rest).
        let urgent: Vec<Asset> = orchard_flow::assets::ALL.into_iter().filter(|a| a.urgent()).collect();
        assert_eq!(urgent, [Asset::PlatformLayer, Asset::Palera1n, Asset::Chain, Asset::Overlay, Asset::Ramdisk]);
        // Only a thread that was told to waits; any other download goes on.
        assert!(!paused());
        WAITS_AT.with(|at| *at.borrow_mut() = Some(gate.clone()));
        assert!(paused());
        WAITS_AT.with(|at| *at.borrow_mut() = None);
    }

    /// A fetch ahead asks for what the start asks for, by the start's own
    /// calls: after it the start finds everything in the cache. The lists
    /// per route, and each against the line of the start that reads it.
    #[test]
    fn a_start_after_the_asset_downloads_nothing() {
        use orchard_flow::Start;
        // The iBSS route: m1n1's Mach-O build, the stub of a two-stage
        // chip, Apple's boot files. No Pongo, no plain m1n1.
        assert_eq!(chain_needs(Some(Start::Ibss), false, false), [Need::M1n1Macho, Need::Iboot]);
        assert_eq!(chain_needs(Some(Start::Ibss), false, true), [Need::M1n1Macho, Need::MonitorStub, Need::Iboot]);
        // A 32-bit board: its m1n1 is its release's; Apple's files and the device tree.
        assert_eq!(chain_needs(Some(Start::Ibss), true, false), [Need::Iboot, Need::Img3DeviceTree]);
        // Pongo's routes, and no start in particular: no boot files of Apple's.
        for start in [Some(Start::Palera1n), Some(Start::Checkra1n), None] {
            assert_eq!(chain_needs(start, false, true), [Need::Pongo, Need::M1n1], "{start:?}");
        }
        assert_eq!(ramdisk_needs(true), [Need::RamdiskPrograms, Need::RestoreSystem, Need::KernelPatcher, Need::Pongo]);
        assert_eq!(ramdisk_needs(false), [Need::RamdiskPrograms, Need::RestoreSystem, Need::Iboot]);
        // The starts read exactly these, by these calls (their sources):
        // a start that takes to another file or another call fails here.
        let reads = |source: &str, calls: &[String]| {
            for call in calls {
                assert!(source.contains(call.as_str()), "the start no longer reads by `{call}`");
            }
        };
        reads(
            include_str!("ibss.rs"),
            &[
                format!("executor.orchard_file(\"{M1N1_MACHO}\")"),
                format!("executor.orchard_file(\"{MONITOR_STUB}\")"),
                "boot_firmware::Plan::new(&catalog, &board, Some(\"iboot\"))".into(),
                "plan.prepare(&board, &store, &Boot { chain: Some(\"iboot\"), keys, im4m })".into(),
                "boot_firmware::Plan::new(catalog, board, Some(\"iboot\"))".into(),
                "plan.img3_devicetree(board, store, keys)".into(),
                "crate::chain::release_m1n1_armv7(executor, &board.name)".into(),
            ],
        );
        reads(
            include_str!("chain.rs"),
            &[
                "executor.download(&executor.orchard_tools()?.m1n1)".into(),
                "executor.pongo_image()".into(),
                "rel.logo.as_ref().map(|l| executor.download(l)".into(),
                // The launcher's start: by the same route, the same files.
                "let ibss = !pongo && executor.boot_route(&device.board)?.name == \"ibss\";".into(),
                "crate::ibss::start(executor, session, &device.board, None, |m1n1| image(given.unwrap_or_else(|| m1n1.to_vec())))?;".into(),
                "executor.download(rel.install_tools()?)".into(),
                "executor.download(receipt)".into(),
            ],
        );
        reads(
            include_str!("ramdisk_access.rs"),
            &[
                "executor.ramdisk_programs(files)".into(),
                "let restore = firmware(&catalog, device)?;".into(),
                "orchard_boards::ramdisk::fetch_url_heard(&store, &board, &restore.url,".into(),
                "executor.pongo_kernel_patcher()".into(),
                "dir.join(\"kpf.bin\")".into(),
            ],
        );
    }

    /// The reads a fetch hands a predicate (Apple's restore system, the
    /// boot files) are told when it is replaced, on whichever thread asks:
    /// palera1n chosen as the start ends what was under way for iBSS.
    #[test]
    fn a_replaced_fetch_tells_the_reads_it_handed_a_predicate() {
        use orchard_flow::Start;
        let dir = std::env::temp_dir().join(format!("stop-predicate-test-{}", std::process::id()));
        let (tell, told) = std::sync::mpsc::channel::<orchard_cache::http::Go>();
        let tell = Mutex::new(tell);
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (me, heard) = faked(&dir, move |_, _| {
            tell.lock().unwrap().send(still_needed()).unwrap();
            wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).expect("the choice changes");
            Ok(())
        });
        me.want_chain(Some(Start::Ibss));
        me.want_ramdisk(true, None);
        me.run(&Effect::Fetch(Asset::Chain), None);
        me.run(&Effect::Fetch(Asset::Ramdisk), None);
        let (first, second) = (told.recv_timeout(Duration::from_secs(10)).unwrap(), told.recv_timeout(Duration::from_secs(10)).unwrap());
        // Asked from this thread, as a read's fork on another one would.
        assert!(first() && second());
        me.want_chain(Some(Start::Palera1n));
        assert!(first() != second(), "the boot files' fetch alone is for nothing now");
        me.want_ramdisk(false, None);
        assert!(!first() && !second());
        go_on.send(()).unwrap();
        go_on.send(()).unwrap();
        assert!(heard.recv_timeout(Duration::from_millis(500)).is_err(), "neither reports anything");
        // Outside a fetch nothing is ever stopped.
        assert!(still_needed()());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fetch for another start, or for a helper the ramdisk no longer
    /// is, is for nothing; the same choice again changes nothing.
    #[test]
    fn another_start_or_helper_ends_its_fetch() {
        use orchard_flow::Start;
        let (tx, _rx) = std::sync::mpsc::channel();
        let me = Executor::new(None, std::path::Path::new("/nonexistent"), tx);
        let started = me.epochs.now();
        me.want_chain(None);
        me.want_ramdisk(false, None);
        assert_eq!(me.epochs.now(), started);
        me.want_chain(Some(Start::Ibss));
        me.want_chain(Some(Start::Ibss));
        assert!(stale(Asset::Chain, started, me.epochs.now()) && !stale(Asset::Ramdisk, started, me.epochs.now()));
        let ibss = me.epochs.now();
        me.want_chain(Some(Start::Palera1n));
        assert!(stale(Asset::Chain, ibss, me.epochs.now()));
        me.want_ramdisk(true, None);
        let wanted = me.epochs.now();
        me.want_ramdisk(true, Some(std::path::Path::new("/files")));
        assert!(!stale(Asset::Ramdisk, wanted, me.epochs.now()), "the same helper");
        me.want_ramdisk(false, None);
        assert!(stale(Asset::Ramdisk, wanted, me.epochs.now()));
        assert!(!stale(Asset::Palera1n, started, me.epochs.now()), "the tools go by their own");
    }

    /// Which change ends which fetch: every asset against every epoch.
    #[test]
    fn a_fetch_is_stale_once_what_it_is_for_was_replaced() {
        let started = Epoch::default();
        let system = Epoch { system: 1, ..started };
        let orchard = Epoch { orchard: 1, ..started };
        let route = Epoch { route: 1, ..started };
        let board = Epoch { board: 1, ..started };
        let chain = Epoch { chain: 1, ..started };
        let ramdisk = Epoch { ramdisk: 1, ..started };
        // (asset, another system or channel, another orchard, other tools,
        // another board, another start, the ramdisk no longer the helper)
        let table = [
            (Asset::RootImage, true, false, false, false, false, false),
            (Asset::KernelPackage, true, true, false, true, false, false),
            (Asset::PlatformLayer, false, true, false, true, false, false),
            (Asset::Firmware, false, true, false, true, false, false),
            (Asset::Chain, false, true, false, true, true, false),
            (Asset::Palera1n, false, false, true, false, false, false),
            (Asset::Overlay, false, false, false, false, false, false),
            (Asset::Ramdisk, false, true, false, true, false, true),
        ];
        assert_eq!(table.len(), orchard_flow::assets::ALL.len());
        for (asset, by_system, by_orchard, by_route, by_board, by_chain, by_ramdisk) in table {
            assert!(!stale(asset, started, started), "{asset:?}: nothing changed");
            assert_eq!(stale(asset, started, system), by_system, "{asset:?}: another system");
            assert_eq!(stale(asset, started, orchard), by_orchard, "{asset:?}: another orchard");
            assert_eq!(stale(asset, started, route), by_route, "{asset:?}: other tools");
            assert_eq!(stale(asset, started, board), by_board, "{asset:?}: another board");
            assert_eq!(stale(asset, started, chain), by_chain, "{asset:?}: another start");
            assert_eq!(stale(asset, started, ramdisk), by_ramdisk, "{asset:?}: the ramdisk is no longer the helper");
        }
    }

    /// An executor whose fetches are `fetcher`, and what it reports.
    fn faked(dir: &Path, fetcher: impl Fn(&Executor, Asset) -> Result<()> + Send + Sync + 'static) -> (Executor, std::sync::mpsc::Receiver<Event>) {
        let (events, heard) = std::sync::mpsc::channel();
        let mut me = Executor::new(Some(dir), &dir.join("cache"), events);
        me.fetcher = Some(Arc::new(fetcher));
        (me, heard)
    }

    /// Two files of a fetch, as receipts of files on this computer.
    fn two_files(dir: &Path) -> [Receipt; 2] {
        std::fs::create_dir_all(dir).unwrap();
        ["first", "second"].map(|name| {
            std::fs::write(dir.join(name), name).unwrap();
            Receipt { url: format!("file://{}", dir.join(name).display()), bytes: name.len() as u64, sha256: hex(&Sha256::digest(name.as_bytes())), expanded_bytes: None }
        })
    }

    /// The tools of a helper or start chosen in place of the one before:
    /// the fetch of the old ones ends between two of its files (its download
    /// is asked whether to go on, and hears no), and it reports nothing, so
    /// its "ready" is never taken for the new choice's. The new fetch reports.
    #[test]
    fn the_tools_of_another_choice_end_the_fetch_before() {
        let dir = std::env::temp_dir().join(format!("route-epoch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = two_files(&dir);
        let asked = Arc::new(Mutex::new(Vec::new()));
        // The first fetch is held after its first file until the choice changed.
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(Some(wait));
        let (at_first, first_in) = std::sync::mpsc::channel::<()>();
        let at_first = Mutex::new(at_first);
        let (said, files_in) = (asked.clone(), files.clone());
        let (me, heard) = faked(&dir, move |me, _| {
            let held = wait.lock().unwrap().take();
            me.download(&files_in[0])?;
            if let Some(held) = held {
                at_first.lock().unwrap().send(()).unwrap();
                held.recv_timeout(Duration::from_secs(10)).expect("the choice changes");
            }
            let go = needed();
            said.lock().unwrap().push(go);
            if !go {
                return Err(Error::new(Code::Io, "stopped: no longer needed"));
            }
            me.download(&files_in[1]).map(drop)
        });
        me.want(vec![Tool::Palera1n { two: false }]);
        me.run(&Effect::Fetch(Asset::Palera1n), None);
        first_in.recv_timeout(Duration::from_secs(10)).expect("the first file is in");
        // The same tools asked for again change nothing.
        let before = me.epochs.now();
        me.want(vec![Tool::Palera1n { two: false }]);
        assert_eq!(me.epochs.now(), before);
        me.want(vec![Tool::Gaster]);
        assert_eq!(me.epochs.now(), Epoch { route: before.route + 1, ..before });
        go_on.send(()).unwrap();
        me.run(&Effect::Fetch(Asset::Palera1n), None);
        // One report: the new choice's.
        assert_eq!(heard.recv_timeout(Duration::from_secs(10)), Ok(Event::AssetReady(Asset::Palera1n)));
        assert!(heard.recv_timeout(Duration::from_millis(300)).is_err(), "the fetch of the tools before reports nothing");
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(asked, [false, true], "the old fetch heard no, the new one yes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same unit turns out to be another board (iOS names one model for
    /// two boards): what was fetched for the first reports nothing, and a
    /// fetch begun before any board was known is no board's.
    #[test]
    fn the_files_of_another_board_end_the_fetch_before() {
        let dir = std::env::temp_dir().join(format!("board-epoch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (me, heard) = faked(&dir, move |_, asset| {
            // The first board's layer is still on its way when the second comes.
            if matches!(asset, Asset::PlatformLayer | Asset::Chain) {
                wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).expect("the other board comes");
            }
            Ok(())
        });
        let device = |board: &str| {
            let mut device = crate::demo::device();
            device.board = board.into();
            device
        };
        // The launcher's Pongo and m1n1, before a device: no board's.
        me.run(&Effect::Fetch(Asset::Chain), None);
        let before = me.epochs.now();
        me.run(&Effect::Fetch(Asset::PlatformLayer), Some(&device("n71")));
        assert_eq!(me.epochs.now(), before, "the first board replaces none");
        me.run(&Effect::Fetch(Asset::Firmware), Some(&device("n71m")));
        assert_eq!(me.epochs.now(), Epoch { board: before.board + 1, ..before });
        go_on.send(()).unwrap();
        go_on.send(()).unwrap();
        let mut ready = vec![heard.recv_timeout(Duration::from_secs(10)), heard.recv_timeout(Duration::from_secs(10))];
        ready.sort_by_key(|e| format!("{e:?}"));
        assert_eq!(ready, [Ok(Event::AssetReady(Asset::Chain)), Ok(Event::AssetReady(Asset::Firmware))]);
        assert!(heard.recv_timeout(Duration::from_millis(300)).is_err(), "the first board's layer reports nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every asset has a percent of its own, and none says 100 before it is
    /// ready; a download outside an asset's fetch counts for none.
    #[test]
    fn a_fetch_says_how_far_it_is() {
        std::thread::spawn(|| {
            fetched(1, 2);
            FETCHING.with(|f| f.set(Some(Asset::Overlay)));
            assert_eq!(fetch_percent(Asset::Overlay), 0);
            fetched(9, 20);
            assert_eq!(fetch_percent(Asset::Overlay), 45);
            fetched(20, 20);
            assert_eq!(fetch_percent(Asset::Overlay), 99);
        })
        .join()
        .unwrap();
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
            e.tools.set(crate::orchard_tools::Tools { build: "newest".into(), pongo: data("newest"), m1n1: data("newest"), board_data: data("newest") });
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

    #[test]
    fn board_data_unpacks_only_board_data() {
        let dir = std::env::temp_dir().join(format!("board-data-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let archive = gz(&[
            Entry { path: "devices/j71b/device.toml", mode: 0o644, data: b"x" },
            Entry { path: "./chips/t8010.toml", mode: 0o644, data: b"y" },
            Entry { path: "features.toml", mode: 0o644, data: b"z" },
            Entry { path: "routes.toml", mode: 0o644, data: b"r" },
            Entry { path: "src/orchard/cli.py", mode: 0o644, data: b"no" },
            Entry { path: "devices/../../escape", mode: 0o644, data: b"no" },
        ]);
        unpack_board_data(&archive, &dir).unwrap();
        assert!(dir.join("devices/j71b/device.toml").is_file());
        assert!(dir.join("chips/t8010.toml").is_file());
        assert!(dir.join("features.toml").is_file());
        assert!(dir.join("routes.toml").is_file(), "the routes decide which helpers and starts a device has");
        assert!(!dir.join("src").exists());
        assert!(!dir.parent().unwrap().join("escape").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let empty = gz(&[Entry { path: "README.md", mode: 0o644, data: b"" }]);
        assert!(unpack_board_data(&empty, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the whole review found in the downloads, turned round.
#[cfg(test)]
mod review_tests {
    use super::*;

    fn faked(dir: &Path, fetcher: impl Fn(&Executor, Asset) -> Result<()> + Send + Sync + 'static) -> (Executor, std::sync::mpsc::Receiver<Event>) {
        let (events, heard) = std::sync::mpsc::channel();
        let mut me = Executor::new(Some(dir), &dir.join("cache"), events);
        me.fetcher = Some(Arc::new(fetcher));
        (me, heard)
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("review-fetch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 10. The ramdisk route's files stay wanted across the steps of a
    /// drop-off (the driver goes by the flow's asset, `wants_ramdisk`):
    /// their fetch goes on, and what came of it is said.
    #[test]
    fn a_ramdisk_fetch_that_stays_wanted_says_what_came_of_it() {
        let dir = scratch("ramdisk");
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (me, heard) = faked(&dir, move |_, _| {
            wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).expect("let go");
            Ok(())
        });
        let device = crate::demo::device();
        me.want_ramdisk(true, None);
        me.run(&Effect::Fetch(Asset::Ramdisk), Some(&device));
        // Detached on Found, attached again: wanted on both steps.
        me.want_ramdisk(true, None);
        me.want_ramdisk(true, None);
        go_on.send(()).unwrap();
        let said = heard.recv_timeout(Duration::from_secs(5)).expect("the fetch says how it ended");
        assert!(matches!(said, Event::AssetReady(Asset::Ramdisk)), "{said:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 11. What a start needs fails on the network: between two tries the
    /// gate is open and the root downloads; a fetch replaced meanwhile is
    /// over at once, not after its wait.
    #[test]
    fn the_gate_is_open_while_an_urgent_fetch_waits_to_try_again() {
        let dir = scratch("gate");
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tried = tries.clone();
        let (me, heard) = faked(&dir, move |_, asset| match asset {
            Asset::Chain => {
                tried.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(Error::new(Code::Network, "no route to host"))
            }
            _ => Ok(()),
        });
        me.want_chain(Some(orchard_flow::Start::Ibss));
        me.run(&Effect::Fetch(Asset::Chain), None);
        std::thread::sleep(Duration::from_millis(700));
        // The fetch is asleep before its second try.
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!me.gate.busy(), "open during the wait between two tries");
        let waited = std::time::Instant::now();
        me.gate.wait(&|| true);
        assert!(waited.elapsed() < Duration::from_millis(300), "the root goes on at once");
        assert!(heard.try_recv().is_err(), "nothing is said yet");
        // It is tried again after 2 s, and held for the try alone.
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(!me.gate.busy());
        // Another start: the fetch for the one before ends within its
        // look, though its next wait is 3 s.
        me.want_chain(Some(orchard_flow::Start::Palera1n));
        std::thread::sleep(Duration::from_millis(400));
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 2, "no third try for a start nobody takes");
        assert!(heard.try_recv().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 13. A fetch told which asking it answers hands that back with what
    /// came of it; one that wasn't told reports as it always did.
    #[test]
    fn a_fetch_hands_back_which_asking_it_answers() {
        let dir = scratch("asked");
        let (me, heard) = faked(&dir, |_, asset| match asset {
            Asset::Firmware => Err(Error::new(Code::NotFound, "the release does not cover it")),
            _ => Ok(()),
        });
        me.run_asked(&Effect::Fetch(Asset::PlatformLayer), None, Some(7));
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(Event::AssetReadyAt(Asset::PlatformLayer, 7)));
        me.run_asked(&Effect::Fetch(Asset::Firmware), None, Some(3));
        let said = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(said, Event::AssetFailedAt(Asset::Firmware, 3, Cause::Other, _)), "{said:?}");
        me.run(&Effect::Fetch(Asset::PlatformLayer), None);
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(Event::AssetReady(Asset::PlatformLayer)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 11. While the fetch itself runs, the gate is shut as before.
    #[test]
    fn the_gate_is_shut_while_an_urgent_fetch_runs() {
        let dir = scratch("shut");
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (me, heard) = faked(&dir, move |_, _| {
            wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).expect("let go");
            Ok(())
        });
        me.run(&Effect::Fetch(Asset::PlatformLayer), None);
        std::thread::sleep(Duration::from_millis(300));
        assert!(me.gate.busy());
        go_on.send(()).unwrap();
        assert!(matches!(heard.recv_timeout(Duration::from_secs(5)).unwrap(), Event::AssetReady(Asset::PlatformLayer)));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!me.gate.busy());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
