//! Board data from an orchard data directory: `devices/<board>/device.toml`,
//! with the boot recipe in `boot.json` and the peripheral firmware recipe in
//! the file `device.toml` names. The files are read as orchard writes them.
use orchard_cache::{Code, Context, Error, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct Catalog {
    root: PathBuf,
    devices: PathBuf,
    files: Option<Arc<BTreeMap<PathBuf, Vec<u8>>>>,
}

/// One board, as `device.toml` describes it.
#[derive(Debug, Clone)]
pub struct Board {
    /// The directory name, such as `j71b`.
    pub name: String,
    pub display_name: String,
    /// Apple product types, such as `iPad7,5`.
    pub products: Vec<String>,
    /// Chip and board numbers as the device reports them in DFU mode.
    pub chip: u32,
    pub board: u32,
    /// Support status: `supported` for a board Orchard builds for.
    pub status: String,
    /// Kernel platform and DTB name.
    pub platform: Option<String>,
    pub dtb: Option<String>,
    /// Feature states (`working`, `untested`, `missing`, `none`), in the
    /// order of the board file.
    pub features: Vec<(String, String)>,
    /// How the device reaches the boot route (`[boot] entries`): `kdfu`
    /// where its own jailbroken iOS starts a patched iBSS (kloader), so its
    /// DFU mode carries no PWND mark yet the loader is already ours.
    pub entries: Vec<String>,
    /// A filesystem resize performed by a separately released driver before
    /// the ordinary install flow, where this board needs one.
    pub resize: Option<Resize>,
    root: PathBuf,
    dir: PathBuf,
    files: Option<Arc<BTreeMap<PathBuf, Vec<u8>>>>,
    peripheral_recipe: Option<String>,
}

/// A board's external filesystem-resize contract. Board data selects the
/// driver protocol and binds its release index; the driver owns the operation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resize {
    pub filesystem: String,
    pub tool: String,
    pub ticket_kind: String,
    #[serde(default)]
    pub builds: Vec<String>,
    #[serde(default = "resize_protocol_v1")]
    pub protocol: u32,
    #[serde(default)]
    pub routes: Option<ResizeRoutes>,
    #[serde(default)]
    pub driver_index: Option<ResizeDriverIndex>,
    #[serde(default)]
    pub native_provider_index: Option<ResizeDriverIndex>,
}

/// The two recovery systems an external resize driver uses around its table
/// mutation. Route names are entries in Orchard's boot-route catalog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResizeRoutes {
    pub native: String,
    pub linux: String,
}

/// A content-addressed driver index. The index selects an archive for the
/// current host, so board data stays independent of the installer's host.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResizeDriverIndex {
    pub url: String,
    #[serde(rename = "bytes")]
    pub size: u64,
    pub sha256: String,
}

fn resize_protocol_v1() -> u32 {
    1
}

impl Resize {
    fn check(mut self) -> Result<Self> {
        let slug = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !slug(&self.filesystem) {
            return Err(Error::new(Code::Format, "resize filesystem is not a lowercase name"));
        }
        if !slug(&self.tool) {
            return Err(Error::new(Code::Format, "resize tool is not a lowercase name"));
        }
        let dotted = |value: &str| !value.is_empty() && value.split('.').all(slug) && value.bytes().any(|b| b == b'.');
        if !dotted(&self.ticket_kind) {
            return Err(Error::new(Code::Format, "resize ticket_kind is not a dotted lowercase name"));
        }
        if self.builds.is_empty() || self.builds.iter().any(|build| build.is_empty() || !build.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())) {
            return Err(Error::new(Code::Format, "resize builds must name at least one Apple build"));
        }
        let mut unique = self.builds.clone();
        unique.sort();
        unique.dedup();
        if unique.len() != self.builds.len() {
            return Err(Error::new(Code::Format, "resize builds contain a duplicate"));
        }
        if self.protocol != 1 {
            return Err(Error::new(Code::Unsupported, format!("resize driver protocol {} is not supported", self.protocol)));
        }
        if let Some(routes) = &self.routes {
            if !slug(&routes.native) || !slug(&routes.linux) || routes.native == routes.linux {
                return Err(Error::new(Code::Format, "resize recovery routes must be different lowercase names"));
            }
        }
        for (name, index) in [
            ("driver", &mut self.driver_index),
            ("native provider", &mut self.native_provider_index),
        ] {
            let Some(index) = index else { continue };
            if !(index.url.starts_with("https://") || index.url.starts_with("file://")) {
                return Err(Error::new(Code::Format, format!("resize {name} index URL must use HTTPS or file://")));
            }
            if index.size == 0 {
                return Err(Error::new(Code::Format, format!("resize {name} index has zero bytes")));
            }
            if index.sha256.len() != 64 || !index.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::new(Code::Format, format!("resize {name} index sha256 is not 64 hex digits")));
            }
            index.sha256.make_ascii_lowercase();
        }
        Ok(self)
    }
}

/// A chip, from `chips/*.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Chip {
    pub cpid: u32,
    /// The marketing name, such as `A10`.
    pub name: String,
    pub soc: String,
    /// `arm64` or `arm`; chains and loaders are per architecture.
    #[serde(default)]
    pub architecture: String,
    /// The boot stages the chip loads, such as `["iBSS", "iBEC"]`.
    #[serde(default)]
    pub stages: Vec<String>,
    /// The chip's boot image format, `im4p` (64-bit IMG4) or `img3` (32-bit).
    #[serde(default)]
    pub image_format: String,
    /// The page size its kernel runs with, in bytes.
    #[serde(default)]
    pub page_size: u32,
    /// The iBoot patcher of the `ibss` route where it is not the open
    /// patcher of the image format: `cascadia-anchor` on the A12 and A12X.
    #[serde(default)]
    pub patcher: String,
    /// What enters the chip's boot ROM where gaster cannot: `usbliter8`, a
    /// board the device is plugged into, which leaves its mark in DFU mode.
    #[serde(default)]
    pub entry: String,
}

/// A feature from `features.toml`: its key and its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feature {
    pub key: String,
    pub label: String,
}

/// Which recipe of a board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Files the boot chain needs, from `boot.json`.
    Boot,
    /// Firmware for the board's peripherals, from the board's firmware recipe.
    Peripheral,
}

/// A firmware archive, the files a recipe takes from it, and for peripheral
/// recipes, the files it makes from them.
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    pub ipsw: Ipsw,
    pub inputs: BTreeMap<String, Input>,
    pub outputs: Vec<Output>,
}

/// A file a peripheral recipe makes.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// Path below the firmware root, such as `lib/firmware/brcm/…`.
    pub destination: String,
    pub check: Check,
    /// Each step works on the previous one's result; the first reads an input.
    pub steps: Vec<Step>,
}

/// How an output is known to be right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Sha256(String),
    /// Not yet checked against real inputs, for the stated reason. Such
    /// outputs are not installed.
    Pending(String),
}

/// One step as the recipe writes it. Its name and parameters are checked by
/// the code that runs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub name: String,
    pub input: Option<String>,
    pub params: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Ipsw {
    pub version: String,
    pub build: String,
    pub url: String,
    #[serde(rename = "bytes")]
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub location: Location,
    /// SHA-256 of the file, where the recipe records one.
    pub sha256: Option<String>,
}

/// Where a recipe input lives in the firmware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// A member of the archive.
    Member(String),
    /// A file in the system volume, relative to its root.
    System(String),
    /// Hash-pinned region of a file in the IPSW system volume.
    SystemRange {
        path: String,
        offset: u64,
        bytes: u64,
    },
    /// The decoded kernel (the Mach-O inside the IM4P), which is what a
    /// recipe's hash for it covers. `board` names another board's kernel by
    /// its device class, such as `n102ap`; `restore` another restore image,
    /// pinned like the recipe's own, to take it from.
    Kernelcache {
        board: Option<String>,
        restore: Option<Ipsw>,
    },
    /// A member of another restore image, pinned like the recipe's own:
    /// firmware the board's own build lacks in the version its driver was
    /// written for (the A12's GPU firmware from 17.1.1 for an iBoot from
    /// 18.7.10).
    MemberOf { member: String, restore: Ipsw },
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Location::Member(m) => write!(f, "member {m}"),
            Location::MemberOf { member, restore } => {
                write!(f, "member {member} in {} {}", restore.version, restore.build)
            }
            Location::System(p) => write!(f, "system file {p}"),
            Location::SystemRange {
                path,
                offset,
                bytes,
            } => write!(f, "system file {path}, {bytes} bytes at {offset}"),
            Location::Kernelcache { board, restore } => {
                write!(f, "kernelcache")?;
                if let Some(board) = board {
                    write!(f, " of {board}")?;
                }
                match restore {
                    Some(ipsw) => write!(f, " in {} {}", ipsw.version, ipsw.build),
                    None => Ok(()),
                }
            }
        }
    }
}

/// A board's boot data, from `boot.json` (schema 2): the firmware builds it
/// names, per chain the recipes that build that chain's images, and what a
/// loader needs to know about the board.
#[derive(Debug, Clone)]
pub struct BootData {
    /// Firmware archives by build, such as `12H321`.
    pub firmware: BTreeMap<String, Firmware>,
    /// Chain recipes by chain name, such as `iboot`; each in order of preference.
    pub chains: BTreeMap<String, Vec<ChainRecipe>>,
    /// By loader name, as the file writes it. The code that runs a loader
    /// checks its keys.
    pub loaders: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

/// One firmware archive and the files a chain takes from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Firmware {
    pub ipsw: Ipsw,
    pub inputs: BTreeMap<String, Input>,
    /// Sourced public defaults, keyed by exact archive member.
    pub keys: BTreeMap<String, PublicKey>,
    /// Inputs that iBoot loads as firmware before it starts the kernel (the
    /// BuildManifest's `IsLoadedByiBoot`), by input name, in the order they
    /// are sent.
    pub loaded_by_iboot: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct PublicKey {
    pub kind: String,
    pub key: String,
    pub iv: String,
    pub source: String,
}

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicKey")
            .field("kind", &self.kind)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl PublicKey {
    pub fn decode(&self, kind: &str) -> Result<orchard_formats::crypto::Key> {
        use orchard_formats::crypto::{hex, Key};
        let key = hex(&self.key)?;
        let iv = hex(&self.iv)?;
        if self.kind != kind
            || self.source.trim().is_empty()
            || !matches!(key.len(), 16 | 24 | 32)
            || iv.len() != 16
        {
            return Err(Error::new(
                Code::Format,
                "invalid public firmware key (values suppressed)",
            ));
        }
        Ok(Key {
            key,
            iv: iv.try_into().unwrap(),
        })
    }
}

/// One way to build a chain's images for a board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainRecipe {
    /// The firmware build this recipe uses, a key of [`BootData::firmware`].
    pub firmware: String,
    /// The patch steps for each stage (`iBSS`, `iBEC`), in order.
    pub patch: BTreeMap<String, Vec<BootStep>>,
    /// The SHA-256 of a built image by file name, where one has been measured.
    pub outputs: BTreeMap<String, String>,
    pub source: String,
}

/// One patch step of a boot image. Its name and parameters are checked by the
/// code that runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootStep {
    pub name: String,
    pub params: serde_json::Map<String, serde_json::Value>,
}

impl BootData {
    /// The board's only chain when it has one, else an error naming the choice.
    pub fn sole_chain(&self) -> Result<(&str, &ChainRecipe)> {
        let mut chains = self.chains.iter();
        let (name, recipes) = chains
            .next()
            .ok_or_else(|| Error::new(Code::NotFound, "the board offers no boot chain"))?;
        if chains.next().is_some() {
            let mut names: Vec<_> = self.chains.keys().map(String::as_str).collect();
            names.sort_unstable();
            return Err(
                Error::new(Code::Ambiguous, "the board offers several boot chains")
                    .hint(format!("choose one with --chain: {}", names.join(", "))),
            );
        }
        self.first(name, recipes)
    }

    /// The chain's preferred recipe, by name.
    pub fn chain(&self, name: &str) -> Result<(&str, &ChainRecipe)> {
        let (key, recipes) = self.chains.get_key_value(name).ok_or_else(|| {
            let mut names: Vec<_> = self.chains.keys().map(String::as_str).collect();
            names.sort_unstable();
            Error::new(Code::NotFound, format!("the board has no {name} chain"))
                .hint(format!("it offers: {}", names.join(", ")))
        })?;
        self.first(key, recipes)
    }

    fn first<'a>(
        &self,
        name: &'a str,
        recipes: &'a [ChainRecipe],
    ) -> Result<(&'a str, &'a ChainRecipe)> {
        recipes
            .first()
            .map(|r| (name, r))
            .ok_or_else(|| Error::new(Code::Format, format!("chain {name} lists no recipe")))
    }

    /// The firmware a chain recipe names, as a [`Recipe`] of archive and inputs.
    pub fn recipe(&self, chain: &ChainRecipe) -> Result<Recipe> {
        let firmware = self.firmware.get(&chain.firmware).ok_or_else(|| {
            Error::new(
                Code::Format,
                format!(
                    "a chain names firmware build {}, which is not listed",
                    chain.firmware
                ),
            )
        })?;
        Ok(Recipe {
            ipsw: firmware.ipsw.clone(),
            inputs: firmware.inputs.clone(),
            outputs: Vec::new(),
        })
    }
}

impl Catalog {
    /// Opens a catalog from authenticated, immutable file bytes. Paths are
    /// relative to `dir`; later catalog and board reads use only this map.
    pub fn from_files(dir: &Path, files: BTreeMap<PathBuf, Vec<u8>>) -> Result<Catalog> {
        if files.is_empty()
            || files.keys().any(|path| {
                path.is_absolute()
                    || path.components().any(|component| {
                        !matches!(component, std::path::Component::Normal(_))
                    })
            })
        {
            return Err(Error::new(
                Code::Format,
                "the in-memory board catalog has an unsafe path",
            ));
        }
        let files = Arc::new(files);
        let has_device = files.keys().any(|path| {
            path.strip_prefix("devices")
                .ok()
                .and_then(Path::parent)
                .is_some_and(|parent| {
                    parent.components().count() == 1
                        && path.file_name().is_some_and(|name| name == "device.toml")
                })
        });
        if !has_device {
            return Err(Error::new(Code::NotFound, "no devices/ directory")
                .context(dir.display()));
        }
        Ok(Catalog {
            root: dir.to_owned(),
            devices: dir.join("devices"),
            files: Some(files),
        })
    }

    /// Opens an orchard data directory, the one that contains `devices/`.
    pub fn open(dir: &Path) -> Result<Catalog> {
        let devices = dir.join("devices");
        if !devices.is_dir() {
            return Err(Error::new(Code::NotFound, "no devices/ directory")
                .context(dir.display())
                .hint("point --data at an orchard checkout, or leave it out to use orchard's main branch"));
        }
        Ok(Catalog {
            root: dir.to_owned(),
            devices,
            files: None,
        })
    }

    /// Whether one regular file exists in this catalog.
    pub fn contains(&self, relative: &Path) -> bool {
        match &self.files {
            Some(files) => files.contains_key(relative),
            None => self.root.join(relative).is_file(),
        }
    }

    /// Reads one UTF-8 file. An in-memory catalog never reopens its source.
    pub fn text(&self, relative: &Path) -> Result<String> {
        let path = self.root.join(relative);
        match &self.files {
            Some(files) => {
                let bytes = files.get(relative).ok_or_else(|| {
                    Error::new(Code::NotFound, "no such file in the board data")
                        .context(path.display())
                })?;
                String::from_utf8(bytes.clone())
                    .map_err(|_| Error::new(Code::Format, "board data is not UTF-8"))
                    .context(path.display())
            }
            None => std::fs::read_to_string(&path).context(path.display()),
        }
    }

    /// Board names, sorted.
    pub fn boards(&self) -> Result<Vec<String>> {
        if let Some(files) = &self.files {
            let mut names = BTreeSet::new();
            for path in files.keys() {
                let Ok(relative) = path.strip_prefix("devices") else {
                    continue;
                };
                if relative.components().count() == 2
                    && relative.file_name().is_some_and(|name| name == "device.toml")
                {
                    let name = relative
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|name| name.to_str())
                        .ok_or_else(|| {
                            Error::new(Code::Format, "a board name is not UTF-8")
                        })?;
                    names.insert(name.to_owned());
                }
            }
            return Ok(names.into_iter().collect());
        }
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.devices).context(self.devices.display())? {
            let entry = entry?;
            if entry.path().join("device.toml").is_file() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn board(&self, name: &str) -> Result<Board> {
        let relative = PathBuf::from("devices").join(name);
        let dir = self.devices.join(name);
        if name.contains(['/', '\\']) || !self.contains(&relative.join("device.toml")) {
            return Err(Error::new(Code::NotFound, "no such board in the data").context(name));
        }
        load(name, self, &relative).context(dir.join("device.toml").display())
    }

    /// The chip with this CPID.
    pub fn chip(&self, cpid: u32) -> Result<Chip> {
        let dir = self.root.join("chips");
        if let Some(files) = &self.files {
            for path in files.keys() {
                if path.parent() == Some(Path::new("chips"))
                    && path.extension().is_some_and(|extension| extension == "toml")
                {
                    let text = self.text(path)?;
                    let chip: Chip = toml::from_str(&text)
                        .map_err(|error| Error::new(Code::Format, error.message().to_owned()))
                        .context(dir.join(path.file_name().unwrap()).display())?;
                    if chip.cpid == cpid {
                        return Ok(chip);
                    }
                }
            }
            return Err(Error::new(
                Code::NotFound,
                format!("no chip {cpid:#x} in the data"),
            ));
        }
        for entry in std::fs::read_dir(&dir).context(dir.display())? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "toml") {
                let text = std::fs::read_to_string(&path).context(path.display())?;
                let chip: Chip = toml::from_str(&text)
                    .map_err(|e| Error::new(Code::Format, e.message().to_owned()))
                    .context(path.display())?;
                if chip.cpid == cpid {
                    return Ok(chip);
                }
            }
        }
        Err(Error::new(
            Code::NotFound,
            format!("no chip {cpid:#x} in the data"),
        ))
    }

    /// The directory the catalog was opened from.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The feature list, in display order.
    pub fn features(&self) -> Result<Vec<Feature>> {
        let path = self.root.join("features.toml");
        let text = self.text(Path::new("features.toml"))?;
        let table: toml::Table = toml::from_str(&text)
            .map_err(|e| Error::new(Code::Format, e.message().to_owned()))
            .context(path.display())?;
        Ok(table
            .into_iter()
            .filter_map(|(key, label)| {
                Some(Feature {
                    key,
                    label: label.as_str()?.to_owned(),
                })
            })
            .collect())
    }

    /// The board of a device running iOS or iPadOS, by the model it reports
    /// (`ProductType`, e.g. iPad7,5).
    pub fn board_for_product(&self, product: &str) -> Result<Board> {
        for name in self.boards()? {
            let b = self.board(&name)?;
            if b.products.iter().any(|p| p == product) {
                return Ok(b);
            }
        }
        Err(Error::new(Code::NotFound, format!("no board for {product} in the data")))
    }

    /// The board a device in DFU mode belongs to, by its chip and board numbers.
    pub fn board_for(&self, chip: u32, board: u32) -> Result<Board> {
        for name in self.boards()? {
            let b = self.board(&name)?;
            if (b.chip, b.board) == (chip, board) {
                return Ok(b);
            }
        }
        Err(Error::new(
            Code::NotFound,
            format!("no board with chip {chip:#x} and board {board:#x} in the data"),
        ))
    }
}

impl Board {
    fn text(&self, name: &str) -> Result<String> {
        let relative = self.dir.join(name);
        let path = self.root.join(&relative);
        match &self.files {
            Some(files) => {
                let bytes = files.get(&relative).ok_or_else(|| {
                    Error::new(Code::NotFound, "no such file in the board data")
                        .context(path.display())
                })?;
                String::from_utf8(bytes.clone())
                    .map_err(|_| Error::new(Code::Format, "board data is not UTF-8"))
                    .context(path.display())
            }
            None => std::fs::read_to_string(&path).context(path.display()),
        }
    }

    fn contains(&self, name: &str) -> bool {
        let relative = self.dir.join(name);
        match &self.files {
            Some(files) => files.contains_key(&relative),
            None => self.root.join(relative).is_file(),
        }
    }

    /// The board's boot data, read from `boot.json`.
    pub fn boot_data(&self) -> Result<BootData> {
        let path = self.root.join(&self.dir).join("boot.json");
        let text = self.text("boot.json")?;
        boot_data(&text).context(path.display())
    }

    /// The board's addresses for Cascadia's loader, from `loaders.cascadia`
    /// in its `boot.json`: eight hexadecimal addresses and where they come
    /// from.
    pub fn cascadia(&self) -> Result<orchard_formats::cascadia::Profile> {
        // orchard's main keeps them in a file of their own beside boot.json.
        let own = self.root.join(&self.dir).join("cascadia.toml");
        let from_boot = self.boot_data()?.loaders.remove("cascadia");
        let mut data = match (from_boot, self.contains("cascadia.toml")) {
            (Some(data), _) => data,
            (None, true) => {
                let text = self.text("cascadia.toml")?;
                let table: toml::Table = toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned())).context(own.display())?;
                let mut data = serde_json::Map::new();
                for (key, value) in table {
                    match value {
                        // Addresses are numbers there, hexadecimal text here.
                        toml::Value::Integer(n) if key != "schema" => {
                            data.insert(key, format!("{n:#x}").into());
                        }
                        _ => {}
                    }
                }
                data
            }
            (None, false) => {
                return Err(Error::new(Code::NotFound, "the board's data has nothing for Cascadia's loader").context(&self.name));
            }
        };
        let what = format!("{}: loaders.cascadia in boot.json", self.name);
        data.remove("source");
        let mut address = |key: &str| -> Result<u32> {
            let value = data.remove(key);
            let text = value.as_ref().and_then(|v| v.as_str());
            text.and_then(|s| u32::from_str_radix(s.strip_prefix("0x")?, 16).ok())
                .ok_or_else(|| {
                    Error::new(Code::Format, format!("{key} is not a hexadecimal address"))
                })
        };
        let profile = orchard_formats::cascadia::Profile {
            load_address: address("load_address").context(&what)?,
            kernel_offset: address("kernel_offset").context(&what)?,
            watchdog_address: address("watchdog_address").context(&what)?,
            l2_address: address("l2_address").context(&what)?,
            ram_start: address("ram_start").context(&what)?,
            ram_end: address("ram_end").context(&what)?,
            initrd_address: address("initrd_address").context(&what)?,
            initrd_limit: address("initrd_limit").context(&what)?,
        };
        if let Some(unknown) = data.keys().next() {
            return Err(Error::new(Code::Format, format!("unknown key {unknown}")).context(&what));
        }
        profile.check().context(&what)?;
        Ok(profile)
    }

    pub fn recipe(&self, kind: Kind) -> Result<Recipe> {
        match kind {
            Kind::Boot => {
                let data = self.boot_data()?;
                // Data that names the firmware and no chains: that firmware.
                if let (true, Some(firmware)) = (data.chains.is_empty(), data.firmware.values().next()) {
                    return Ok(Recipe { ipsw: firmware.ipsw.clone(), inputs: firmware.inputs.clone(), outputs: Vec::new() });
                }
                let (_, chain) = data.sole_chain().or_else(|_| {
                    // For a plain look at the firmware, any chain's recipe does.
                    let (name, recipes) = data.chains.iter().next().ok_or_else(|| {
                        Error::new(Code::NotFound, "the board offers no boot chain")
                    })?;
                    data.first(name, recipes)
                })?;
                data.recipe(chain)
            }
            Kind::Peripheral => {
                let file = self.peripheral_recipe.clone().ok_or_else(|| {
                    Error::new(Code::NotFound, "no peripheral firmware recipe").context(&self.name)
                })?;
                let path = self.root.join(&self.dir).join(&file);
                let text = self.text(&file)?;
                peripheral_recipe(&text).context(path.display())
            }
        }
    }
}

#[derive(Deserialize)]
struct DeviceFile {
    device: DeviceSection,
    #[serde(rename = "match")]
    matching: MatchSection,
    #[serde(default)]
    firmware: FirmwareSection,
    #[serde(default)]
    kernel: KernelSection,
    #[serde(default)]
    support: SupportSection,
    #[serde(default)]
    features: toml::Table,
    #[serde(default)]
    boot: BootSection,
    #[serde(default)]
    resize: Option<Resize>,
}

#[derive(Deserialize, Default)]
struct BootSection {
    #[serde(default)]
    entries: Vec<String>,
}

#[derive(Deserialize, Default)]
struct KernelSection {
    platform: Option<String>,
    dtb: Option<String>,
}

#[derive(Deserialize, Default)]
struct SupportSection {
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct DeviceSection {
    name: String,
    #[serde(default)]
    apple_products: Vec<String>,
}

#[derive(Deserialize)]
struct MatchSection {
    dfu: DfuMatch,
}

#[derive(Deserialize)]
struct DfuMatch {
    chip: u32,
    board: u32,
}

#[derive(Deserialize, Default)]
struct FirmwareSection {
    recipe: Option<String>,
}

fn load(name: &str, catalog: &Catalog, dir: &Path) -> Result<Board> {
    let text = catalog.text(&dir.join("device.toml"))?;
    let file: DeviceFile =
        toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned()))?;
    let resize = file.resize.map(Resize::check).transpose()?;
    Ok(Board {
        name: name.to_owned(),
        display_name: file.device.name,
        products: file.device.apple_products,
        chip: file.matching.dfu.chip,
        board: file.matching.dfu.board,
        status: file.support.status,
        platform: file.kernel.platform,
        dtb: file.kernel.dtb,
        features: file
            .features
            .into_iter()
            .filter_map(|(k, v)| Some((k, v.as_str()?.to_owned())))
            .collect(),
        entries: file.boot.entries,
        resize,
        root: catalog.root.clone(),
        dir: dir.to_owned(),
        files: catalog.files.clone(),
        peripheral_recipe: file.firmware.recipe,
    })
}

/// Fails unless a file's `schema` is the one this version reads, saying which
/// way to resolve the mismatch.
pub fn check_schema(found: u32, want: u32) -> Result<()> {
    match found.cmp(&want) {
        std::cmp::Ordering::Equal => Ok(()),
        std::cmp::Ordering::Less => Err(Error::new(
            Code::Unsupported,
            format!("board data is schema {found}, older than this version reads (schema {want})"),
        )
        .hint("run `orchard data update` for newer board data")),
        std::cmp::Ordering::Greater => Err(Error::new(
            Code::Unsupported,
            format!("board data is schema {found}, newer than this version reads (schema {want})"),
        )
        .hint("update orchard to read this board data")),
    }
}

#[derive(Deserialize)]
struct BootFile {
    schema: u32,
    firmware: BTreeMap<String, FirmwareFile>,
    #[serde(default)]
    chains: BTreeMap<String, Vec<ChainRecipeFile>>,
    #[serde(default)]
    loaders: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct FirmwareFile {
    version: String,
    url: String,
    #[serde(rename = "bytes")]
    size: u64,
    sha256: String,
    inputs: BTreeMap<String, InputFile>,
    #[serde(default)]
    keys: BTreeMap<String, PublicKey>,
    #[serde(default)]
    loaded_by_iboot: Vec<String>,
}

#[derive(Deserialize)]
struct ChainRecipeFile {
    firmware: String,
    #[serde(default)]
    patch: BTreeMap<String, Vec<serde_json::Map<String, serde_json::Value>>>,
    #[serde(default)]
    outputs: BTreeMap<String, String>,
    source: String,
}

/// `boot.json` as orchard's main branch writes it (schema 1): the firmware
/// builds the board's boot stages come from, and nothing about chains.
#[derive(Deserialize)]
struct PlainBootFile {
    firmware: Vec<PlainFirmware>,
    /// What a boot method cannot derive itself, by method name.
    #[serde(default)]
    methods: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct PlainFirmware {
    ipsw: Ipsw,
    inputs: BTreeMap<String, InputFile>,
    /// Public keys by archive member, where the firmware's are published.
    #[serde(default)]
    keys: BTreeMap<String, PublicKey>,
    /// Inputs iBoot loads as firmware, by input name.
    #[serde(default)]
    loaded_by_iboot: Vec<String>,
}

fn plain_boot_data(text: &str) -> Result<BootData> {
    let file: PlainBootFile =
        serde_json::from_str(text).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    let mut firmware = BTreeMap::new();
    for f in file.firmware {
        let inputs = f.inputs.into_iter().map(convert_input).collect::<Result<_>>()?;
        firmware.insert(f.ipsw.build.clone(), Firmware { ipsw: f.ipsw, inputs, keys: f.keys, loaded_by_iboot: f.loaded_by_iboot });
    }
    // `recovery-autogo` holds the addresses of the 32-bit autogo iBEC: the
    // `iboot-autogo` chain, iBoot32Patcher on both stages and the autogo
    // hook on the iBEC.
    let mut chains = BTreeMap::new();
    if let Some(method) = file.methods.get("recovery-autogo") {
        let text = |key: &str| method.get(key).and_then(|v| v.as_str()).ok_or_else(|| Error::new(Code::Format, format!("recovery-autogo has no {key}")));
        let patcher = BootStep { name: "iboot32patcher".into(), params: Default::default() };
        let mut hook = serde_json::Map::new();
        for (ours, theirs) in [("hook", "autogo_hook"), ("original", "autogo_hook_original"), ("trampoline", "autogo_trampoline"), ("cache_flush", "cache_flush"), ("done_flag", "done_flag"), ("usb_continue", "usb_continue")] {
            hook.insert(ours.into(), text(theirs)?.into());
        }
        let recipe = ChainRecipe {
            firmware: text("build")?.to_owned(),
            patch: [("iBSS".to_owned(), vec![patcher.clone()]), ("iBEC".to_owned(), vec![patcher, BootStep { name: "autogo".into(), params: hook }])].into(),
            outputs: BTreeMap::new(),
            source: text("source").unwrap_or_default().to_owned(),
        };
        chains.insert("iboot-autogo".to_owned(), vec![recipe]);
    }
    Ok(BootData { firmware, chains, loaders: BTreeMap::new() })
}

/// Parses `boot.json` into a board's boot data: schema 1 names the firmware
/// only, schema 2 also chains and loaders.
fn boot_data(text: &str) -> Result<BootData> {
    #[derive(Deserialize)]
    struct Schema {
        #[serde(default)]
        schema: u32,
    }
    let seen: Schema =
        serde_json::from_str(text).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    if seen.schema == 1 {
        return plain_boot_data(text);
    }
    let file: BootFile =
        serde_json::from_str(text).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    check_schema(file.schema, 2)?;
    let firmware = file
        .firmware
        .into_iter()
        .map(|(build, f)| {
            let inputs = f
                .inputs
                .into_iter()
                .map(convert_input)
                .collect::<Result<_>>()?;
            Ok((
                build.clone(),
                Firmware {
                    ipsw: Ipsw {
                        version: f.version,
                        build,
                        url: f.url,
                        size: f.size,
                        sha256: f.sha256,
                    },
                    inputs,
                    keys: f.keys,
                    loaded_by_iboot: f.loaded_by_iboot,
                },
            ))
        })
        .collect::<Result<_>>()?;
    let chains = file
        .chains
        .into_iter()
        .map(|(name, recipes)| {
            let recipes = recipes
                .into_iter()
                .map(ChainRecipeFile::into_recipe)
                .collect::<Result<_>>()?;
            Ok((name, recipes))
        })
        .collect::<Result<_>>()?;
    Ok(BootData {
        firmware,
        chains,
        loaders: file.loaders,
    })
}

impl ChainRecipeFile {
    fn into_recipe(self) -> Result<ChainRecipe> {
        let patch = self
            .patch
            .into_iter()
            .map(|(stage, steps)| {
                Ok((
                    stage,
                    steps.into_iter().map(boot_step).collect::<Result<_>>()?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(ChainRecipe {
            firmware: self.firmware,
            patch,
            outputs: self.outputs,
            source: self.source,
        })
    }
}

/// Turns one `{ "step": name, ... }` object into a [`BootStep`].
fn boot_step(mut params: serde_json::Map<String, serde_json::Value>) -> Result<BootStep> {
    let name = match params.remove("step") {
        Some(serde_json::Value::String(name)) => name,
        _ => return Err(Error::new(Code::Format, "a patch step has no name")),
    };
    Ok(BootStep { name, params })
}

#[derive(Deserialize)]
struct RecipeFile {
    /// Absent in a file means 0, which no version reads.
    #[serde(default)]
    schema: u32,
    ipsw: Ipsw,
    inputs: BTreeMap<String, InputFile>,
    #[serde(default)]
    outputs: Vec<OutputFile>,
}

#[derive(Deserialize)]
struct OutputFile {
    destination: String,
    sha256: Option<String>,
    pending: Option<String>,
    steps: Vec<serde_json::Map<String, serde_json::Value>>,
}

impl OutputFile {
    fn into_output(self) -> Result<Output> {
        let check = match (self.sha256, self.pending) {
            (Some(hex), None) => Check::Sha256(hex),
            (None, Some(reason)) => Check::Pending(reason),
            _ => {
                return Err(Error::new(Code::Format, "needs either sha256 or pending")
                    .context(&self.destination))
            }
        };
        let steps = self
            .steps
            .into_iter()
            .map(|mut params| {
                let name = match params.remove("step") {
                    Some(serde_json::Value::String(name)) => name,
                    _ => {
                        return Err(Error::new(Code::Format, "a step has no name")
                            .context(&self.destination))
                    }
                };
                let input = match params.remove("input") {
                    None => None,
                    Some(serde_json::Value::String(input)) => Some(input),
                    Some(_) => {
                        return Err(Error::new(Code::Format, "a step input is not a name")
                            .context(&self.destination))
                    }
                };
                Ok(Step {
                    name,
                    input,
                    params,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Output {
            destination: self.destination,
            check,
            steps,
        })
    }
}

#[derive(Deserialize)]
struct InputFile {
    ipsw: InputLocation,
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct InputLocation {
    zip: Option<String>,
    rootfs: Option<String>,
    range: Option<[u64; 2]>,
    kernelcache: Option<KernelcacheFile>,
    restore: Option<Ipsw>,
}

/// `"kernelcache": true` (the recipe's board) or `"kernelcache": "n102ap"`.
#[derive(Deserialize)]
#[serde(untagged)]
enum KernelcacheFile {
    Own(bool),
    Board(String),
}

fn peripheral_recipe(text: &str) -> Result<Recipe> {
    let file: RecipeFile =
        serde_json::from_str(text).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    // Steps mean what they mean in this schema only.
    check_schema(file.schema, 2)?;
    file.into_recipe()
}

/// Turns one firmware input into its `(name, Input)`, used by both recipe kinds.
fn convert_input((name, input): (String, InputFile)) -> Result<(String, Input)> {
    let InputLocation {
        zip,
        rootfs,
        range,
        kernelcache,
        restore,
    } = input.ipsw;
    let kernelcache = match kernelcache {
        None | Some(KernelcacheFile::Own(false)) => None,
        Some(KernelcacheFile::Own(true)) => Some(None),
        Some(KernelcacheFile::Board(board)) => Some(Some(board)),
    };
    // Another restore image than the recipe's: for an archive member or a
    // named board's kernel, and the input pinned (orchard's recipe.supported).
    if restore.is_some()
        && (input.sha256.is_none()
            || rootfs.is_some()
            || !(zip.is_some() || matches!(kernelcache, Some(Some(_)))))
    {
        return Err(Error::new(
            Code::Format,
            "an input from another restore image needs its sha256 and a member or board",
        )
        .context(format!("input {name}")));
    }
    if range.is_some() && (rootfs.is_none() || input.sha256.is_none()) {
        return Err(
            Error::new(Code::Format, "a file range requires rootfs and sha256").context(&name),
        );
    }
    let location = match (zip, rootfs, kernelcache) {
        (Some(member), None, None) => match restore {
            Some(restore) => Location::MemberOf { member, restore },
            None => Location::Member(member),
        },
        (None, Some(path), None) => match range {
            Some([offset, bytes]) if bytes > 0 && offset.checked_add(bytes).is_some() => {
                Location::SystemRange {
                    path,
                    offset,
                    bytes,
                }
            }
            Some(_) => return Err(Error::new(Code::Format, "invalid file range").context(&name)),
            None => Location::System(path),
        },
        (None, None, Some(board)) => Location::Kernelcache { board, restore },
        _ => {
            return Err(Error::new(Code::Format, "needs exactly one location")
                .context(format!("input {name}")))
        }
    };
    Ok((
        name,
        Input {
            location,
            sha256: input.sha256,
        },
    ))
}

impl RecipeFile {
    fn into_recipe(self) -> Result<Recipe> {
        let inputs = self
            .inputs
            .into_iter()
            .map(convert_input)
            .collect::<Result<_>>()?;
        let outputs = self
            .outputs
            .into_iter()
            .map(OutputFile::into_output)
            .collect::<Result<_>>()?;
        Ok(Recipe {
            ipsw: self.ipsw,
            inputs,
            outputs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const CASCADIA: &str = r#""loaders":{"cascadia":{"load_address":"0x80000000","kernel_offset":"0x8000",
        "watchdog_address":"0x0f103020","l2_address":"0x3e000000","ram_start":"0x80000000",
        "ram_end":"0xa0000000","initrd_address":"0x88000000","initrd_limit":"0x90000000","source":"test"}}"#;

    #[test]
    fn reads_a_boards_addresses_for_cascadias_loader() {
        let dir = tempfile::tempdir().unwrap();
        board(dir.path(), "x", 0x8942, 0x0a, false);
        board(dir.path(), "y", 0x8940, 0x04, false);
        let file = dir.path().join("devices/x/boot.json");
        let with = |loaders: &str| {
            let text = boot_json("Test1,10");
            let text = format!("{},{loaders}}}", text.trim_end().strip_suffix('}').unwrap());
            fs::write(&file, text).unwrap();
        };
        with(CASCADIA);
        let catalog = Catalog::open(dir.path()).unwrap();

        let board = catalog.board("x").unwrap();
        let profile = board.cascadia().unwrap();
        assert_eq!(profile.load_address, 0x8000_0000);
        assert_eq!(profile.initrd_address, 0x8800_0000);
        assert_eq!(profile.watchdog_address, 0x0f10_3020);
        // The chains are read as before.
        assert!(board.boot_data().unwrap().chains.contains_key("iboot"));
        // A board whose boot data names no loader has no such loader.
        let other = catalog.board("y").unwrap();
        assert!(other.boot_data().unwrap().loaders.is_empty());
        assert_eq!(other.cascadia().unwrap_err().code, Code::NotFound);

        // An address that is a number or lacks its prefix, a key this version
        // does not know, a missing address and addresses that overlap are
        // refused.
        let refused = |loaders: String| {
            with(&loaders);
            catalog.board("x").unwrap().cascadia().unwrap_err()
        };
        let number = refused(CASCADIA.replace(r#""0x8000""#, "32768"));
        assert_eq!(
            number.message,
            "x: loaders.cascadia in boot.json: kernel_offset is not a hexadecimal address"
        );
        assert_eq!(
            refused(CASCADIA.replace("0x8000\"", "8000\"")).code,
            Code::Format
        );
        let unknown = refused(CASCADIA.replace(r#""source""#, r#""stack":"0x1","source""#));
        assert!(unknown.message.ends_with("unknown key stack"));
        let missing = refused(CASCADIA.replace(r#""l2_address":"0x3e000000","#, ""));
        assert!(missing
            .message
            .ends_with("l2_address is not a hexadecimal address"));
        let overlap = refused(CASCADIA.replace("0x88000000", "0x80000000"));
        assert!(overlap
            .message
            .ends_with("handoff memory ranges overlap or have invalid alignment"));
    }

    /// A peripheral firmware entry (`firmware.json`), which keeps `build` inline.
    const IPSW: &str = r#""ipsw": {"version": "1.0", "build": "1A1", "url": "https://example.com/x.ipsw", "bytes": 100, "sha256": "00"}"#;

    /// A schema-2 `boot.json` with one firmware build and one `iboot` chain.
    fn boot_json(device: &str) -> String {
        format!(
            r#"{{"schema":2,"device":"{device}",
               "firmware":{{"1A1":{{"version":"1.0","url":"https://example.com/x.ipsw","bytes":100,"sha256":"00",
                 "inputs":{{"iBSS":{{"ipsw":{{"zip":"Firmware/dfu/iBSS.im4p"}},"sha256":"aa"}}}}}}}},
               "chains":{{"iboot":[{{"firmware":"1A1","patch":{{"iBSS":[{{"step":"hbootpatcher"}}]}},"source":"test"}}]}}}}"#
        )
    }

    fn board(root: &Path, name: &str, chip: u32, board: u32, recipe: bool) {
        let dir = root.join("devices").join(name);
        fs::create_dir_all(&dir).unwrap();
        let firmware = if recipe {
            "[firmware]\nrecipe = \"firmware.json\"\n"
        } else {
            ""
        };
        fs::write(
            dir.join("device.toml"),
            format!(
                "schema = 1\n[device]\nprofile = \"{name}\"\nname = \"Test {name}\"\napple_products = [\"Test1,{board}\"]\n\
                 [match.dfu]\nchip = {chip:#x}\nboard = {board:#x}\n\
                 [boot]\nentries = [\"checkra1n\"]\n[support]\nstatus = \"supported\"\n[features]\nwifi = \"working\"\ntouch = \"missing\"\n{firmware}"
            ),
        )
        .unwrap();
        fs::write(dir.join("boot.json"), boot_json(&format!("Test1,{board}"))).unwrap();
        if recipe {
            fs::write(
                dir.join("firmware.json"),
                format!(
                    r#"{{"schema": 2, {IPSW}, "inputs": {{
                        "wifi.bin": {{"ipsw": {{"rootfs": "System/wifi.bin"}}, "sha256": "bb"}},
                        "kernelcache": {{"ipsw": {{"kernelcache": true}}}}}}, "outputs": []}}"#
                ),
            )
            .unwrap();
        }
    }

    fn sample() -> (tempfile::TempDir, Catalog) {
        let root = tempfile::tempdir().unwrap();
        board(root.path(), "x1", 0x8010, 0x18, true);
        board(root.path(), "x2", 0x8011, 0x0a, false);
        fs::create_dir_all(root.path().join("chips")).unwrap();
        fs::write(
            root.path().join("chips/t1.toml"),
            "cpid = 0x8010\nname = \"A10\"\nsoc = \"t8010\"\nstages = [\"iBSS\"]\nimage_format = \"im4p\"\n",
        )
        .unwrap();
        fs::write(
            root.path().join("features.toml"),
            "# comment\ntouch = \"Touchscreen\"\nwifi = \"Wi-Fi\"\n",
        )
        .unwrap();
        let catalog = Catalog::open(root.path()).unwrap();
        (root, catalog)
    }

    #[test]
    fn authenticated_file_catalog_keeps_its_bytes_after_source_changes() {
        let (root, _) = sample();
        fs::write(root.path().join("routes.toml"), "schema = 1\n").unwrap();
        let paths = [
            "devices/x1/device.toml",
            "devices/x1/boot.json",
            "devices/x1/firmware.json",
            "devices/x2/device.toml",
            "devices/x2/boot.json",
            "chips/t1.toml",
            "features.toml",
            "routes.toml",
        ];
        let files = paths
            .iter()
            .map(|relative| {
                (
                    PathBuf::from(relative),
                    fs::read(root.path().join(relative)).unwrap(),
                )
            })
            .collect();
        let catalog = Catalog::from_files(root.path(), files).unwrap();

        fs::write(
            root.path().join("devices/x1/device.toml"),
            "invalid after authentication",
        )
        .unwrap();
        fs::write(root.path().join("devices/x1/boot.json"), b"invalid").unwrap();
        fs::write(root.path().join("chips/t1.toml"), b"invalid").unwrap();
        fs::write(root.path().join("features.toml"), b"invalid").unwrap();
        fs::write(root.path().join("routes.toml"), b"invalid").unwrap();

        let board = catalog.board("x1").unwrap();
        assert_eq!(board.display_name, "Test x1");
        assert_eq!(board.products, ["Test1,24"]);
        assert!(board.boot_data().unwrap().chains.contains_key("iboot"));
        assert_eq!(catalog.chip(0x8010).unwrap().soc, "t8010");
        assert_eq!(catalog.features().unwrap()[0].key, "touch");
        assert_eq!(catalog.text(Path::new("routes.toml")).unwrap(), "schema = 1\n");
        assert!(board
            .recipe(Kind::Peripheral)
            .unwrap()
            .inputs
            .contains_key("wifi.bin"));
    }

    fn resize_board(tail: &str) -> Result<Board> {
        let root = tempfile::tempdir().unwrap();
        board(root.path(), "p105", 0x8942, 0x0a, false);
        let path = root.path().join("devices/p105/device.toml");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str(&format!(
            "[resize]\nfilesystem = \"hfs\"\ntool = \"resize-hfs\"\n\
             ticket_kind = \"resize-hfs.recovery.v1\"\n{tail}\n"
        ));
        fs::write(path, text).unwrap();
        Catalog::open(root.path()).unwrap().board("p105")
    }

    #[test]
    fn reads_a_typed_external_resize_policy() {
        let resize = resize_board(
            "builds = [\"13G36\"]\nprotocol = 1\n\
             [resize.routes]\nnative = \"p105-resize-native\"\nlinux = \"p105-resize-linux\"\n\
             [resize.driver_index]\nurl = \"file:///tmp/driver-index.json\"\nbytes = 91\n\
             sha256 = \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"\n\
             [resize.native_provider_index]\nurl = \"https://example.test/native-index.json\"\nbytes = 123\n\
             sha256 = \"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB\"",
        ).unwrap().resize.unwrap();
        assert_eq!(resize.filesystem, "hfs");
        assert_eq!(resize.tool, "resize-hfs");
        assert_eq!(resize.ticket_kind, "resize-hfs.recovery.v1");
        assert_eq!(resize.builds, ["13G36"]);
        assert_eq!(resize.protocol, 1);
        assert_eq!(resize.routes.unwrap().native, "p105-resize-native");
        let index = resize.driver_index.unwrap();
        assert_eq!(index.size, 91);
        assert_eq!(index.sha256, "a".repeat(64));
        let native = resize.native_provider_index.unwrap();
        assert_eq!(native.size, 123);
        assert_eq!(native.sha256, "b".repeat(64));
    }

    #[test]
    fn the_existing_resize_policy_defaults_to_protocol_one() {
        let resize = resize_board("builds = [\"13G36\"]").unwrap().resize.unwrap();
        assert_eq!(resize.protocol, 1);
        assert!(resize.routes.is_none());
        assert!(resize.driver_index.is_none());
        assert!(resize.native_provider_index.is_none());
    }

    #[test]
    fn refuses_unsafe_or_incomplete_resize_policies() {
        let cases = [
            ("builds = []", Code::Format),
            ("builds = [\"13G36\", \"13G36\"]", Code::Format),
            ("builds = [\"13g36\"]", Code::Format),
            ("builds = [\"13G36\"]\nprotocol = 2", Code::Unsupported),
            ("builds = [\"13G36\"]\nunknown = true", Code::Format),
            ("builds = [\"13G36\"]\n[resize.routes]\nnative = \"same\"\nlinux = \"same\"", Code::Format),
            ("builds = [\"13G36\"]\n[resize.driver_index]\nurl = \"http://example.test/index\"\nbytes = 1\nsha256 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"", Code::Format),
            ("builds = [\"13G36\"]\n[resize.driver_index]\nurl = \"file:///tmp/index\"\nbytes = 0\nsha256 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"", Code::Format),
            ("builds = [\"13G36\"]\n[resize.driver_index]\nurl = \"file:///tmp/index\"\nbytes = 1\nsha256 = \"bad\"", Code::Format),
            ("builds = [\"13G36\"]\n[resize.native_provider_index]\nurl = \"http://example.test/index\"\nbytes = 1\nsha256 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"", Code::Format),
            ("builds = [\"13G36\"]\n[resize.native_provider_index]\nurl = \"file:///tmp/index\"\nbytes = 0\nsha256 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"", Code::Format),
            ("builds = [\"13G36\"]\n[resize.native_provider_index]\nurl = \"file:///tmp/index\"\nbytes = 1\nsha256 = \"bad\"", Code::Format),
        ];
        for (tail, code) in cases {
            assert_eq!(resize_board(tail).unwrap_err().code, code, "{tail}");
        }
    }

    #[test]
    fn reads_chips_and_features() {
        let (_root, catalog) = sample();
        let chip = catalog.chip(0x8010).unwrap();
        assert_eq!((chip.name.as_str(), chip.stages.len()), ("A10", 1));
        assert_eq!(catalog.chip(0x8011).unwrap_err().code, Code::NotFound);
        let features: Vec<_> = catalog
            .features()
            .unwrap()
            .into_iter()
            .map(|f| f.key)
            .collect();
        assert_eq!(features, ["touch", "wifi"]);
        let b = catalog.board("x1").unwrap();
        assert_eq!(b.status, "supported");
        assert_eq!(
            b.features,
            [
                ("wifi".to_owned(), "working".to_owned()),
                ("touch".to_owned(), "missing".to_owned())
            ]
        );
    }

    #[test]
    fn reads_boards() {
        let (_root, catalog) = sample();
        assert_eq!(catalog.boards().unwrap(), ["x1", "x2"]);
        let b = catalog.board("x1").unwrap();
        assert_eq!((b.chip, b.board), (0x8010, 0x18));
        assert_eq!(b.products, ["Test1,24"]);
        assert_eq!(catalog.board_for(0x8011, 0x0a).unwrap().name, "x2");
        assert_eq!(catalog.board("x9").unwrap_err().code, Code::NotFound);
        assert_eq!(catalog.board("../x1").unwrap_err().code, Code::NotFound);
    }

    #[test]
    fn reads_both_recipes() {
        let (_root, catalog) = sample();
        let b = catalog.board("x1").unwrap();
        let boot = b.recipe(Kind::Boot).unwrap();
        assert_eq!((boot.ipsw.size, boot.ipsw.build.as_str()), (100, "1A1"));
        assert_eq!(
            boot.inputs["iBSS"].location,
            Location::Member("Firmware/dfu/iBSS.im4p".into())
        );
        let peripheral = b.recipe(Kind::Peripheral).unwrap();
        assert_eq!(
            peripheral.inputs["wifi.bin"].location,
            Location::System("System/wifi.bin".into())
        );
        assert_eq!(
            peripheral.inputs["kernelcache"].location,
            Location::Kernelcache {
                board: None,
                restore: None
            }
        );
        assert_eq!(peripheral.inputs["kernelcache"].sha256, None);
        let e = catalog
            .board("x2")
            .unwrap()
            .recipe(Kind::Peripheral)
            .unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (Code::NotFound, "x2: no peripheral firmware recipe")
        );
    }

    #[test]
    fn reads_a_member_of_another_restore_image() {
        let restore = r#""restore": {"version": "17.1.1", "build": "21B91", "url": "https://example.com/z.ipsw", "bytes": 300, "sha256": "22"}"#;
        let recipe = |input: &str| {
            peripheral_recipe(&format!(
                r#"{{"schema": 2, {IPSW}, "inputs": {{"gfx": {input}}}, "outputs": []}}"#
            ))
        };
        let read = recipe(&format!(
            r#"{{"ipsw": {{"zip": "Firmware/agx/armfw_g11p.im4p", {restore}}}, "sha256": "dd"}}"#
        ))
        .unwrap();
        let Location::MemberOf { member, restore: image } = &read.inputs["gfx"].location else {
            panic!("not a member of another image");
        };
        assert_eq!(member, "Firmware/agx/armfw_g11p.im4p");
        assert_eq!((image.build.as_str(), image.size), ("21B91", 300));
        assert_eq!(
            read.inputs["gfx"].location.to_string(),
            "member Firmware/agx/armfw_g11p.im4p in 17.1.1 21B91"
        );
        // Pinned, and never a system file of another image.
        for refused in [
            format!(r#"{{"ipsw": {{"zip": "Firmware/agx/armfw_g11p.im4p", {restore}}}}}"#),
            format!(r#"{{"ipsw": {{"rootfs": "usr/sbin/BlueTool", {restore}}}, "sha256": "dd"}}"#),
        ] {
            let e = recipe(&refused).unwrap_err();
            assert_eq!(e.code, Code::Format);
            assert!(e.message.contains("needs its sha256 and a member or board"), "{}", e.message);
        }
    }

    #[test]
    fn reads_a_pinned_range_of_a_system_file() {
        let recipe = |input: &str| {
            peripheral_recipe(&format!(
                r#"{{"schema": 2, {IPSW}, "inputs": {{"pds": {input}}}, "outputs": []}}"#
            ))
        };
        let read =
            recipe(r#"{"ipsw": {"rootfs": "System/cache", "range": [4096, 168]}, "sha256": "ee"}"#)
                .unwrap();
        assert_eq!(
            read.inputs["pds"].location,
            Location::SystemRange {
                path: "System/cache".into(),
                offset: 4096,
                bytes: 168
            }
        );
        assert_eq!(
            read.inputs["pds"].location.to_string(),
            "system file System/cache, 168 bytes at 4096"
        );
        // A range is always pinned, never empty and never past the end of u64.
        for refused in [
            r#"{"ipsw": {"rootfs": "System/cache", "range": [0, 168]}}"#,
            r#"{"ipsw": {"rootfs": "System/cache", "range": [0, 0]}, "sha256": "ee"}"#,
            r#"{"ipsw": {"rootfs": "System/cache", "range": [18446744073709551615, 2]}, "sha256": "ee"}"#,
            r#"{"ipsw": {"zip": "Firmware/x.im4p", "range": [0, 1]}, "sha256": "ee"}"#,
        ] {
            assert_eq!(recipe(refused).unwrap_err().code, Code::Format, "{refused}");
        }
    }

    #[test]
    fn reads_a_kernelcache_from_another_restore_image() {
        let restore = r#""restore": {"version": "12.4", "build": "16G77", "url": "https://example.com/y.ipsw", "bytes": 200, "sha256": "11"}"#;
        let recipe = |input: &str| {
            peripheral_recipe(&format!(
                r#"{{"schema": 2, {IPSW}, "inputs": {{"kc": {input}}}, "outputs": []}}"#
            ))
        };
        let read = recipe(&format!(
            r#"{{"ipsw": {{"kernelcache": "n102ap", {restore}}}, "sha256": "cc"}}"#
        ))
        .unwrap();
        let Location::Kernelcache {
            board,
            restore: image,
        } = &read.inputs["kc"].location
        else {
            panic!("not a kernelcache");
        };
        assert_eq!(board.as_deref(), Some("n102ap"));
        let image = image.as_ref().unwrap();
        assert_eq!(
            (image.build.as_str(), image.size, image.url.as_str()),
            ("16G77", 200, "https://example.com/y.ipsw")
        );
        assert_eq!(
            read.inputs["kc"].location.to_string(),
            "kernelcache of n102ap in 12.4 16G77"
        );
        // Another image's input is pinned and names its board.
        for refused in [
            format!(r#"{{"ipsw": {{"kernelcache": "n102ap", {restore}}}}}"#),
            format!(r#"{{"ipsw": {{"kernelcache": true, {restore}}}, "sha256": "cc"}}"#),
        ] {
            let e = recipe(&refused).unwrap_err();
            assert_eq!(e.code, Code::Format);
            assert!(e.message.contains("needs its sha256 and a member or board"), "{}", e.message);
        }
        // A board's kernel in the recipe's own image.
        let own = recipe(r#"{"ipsw": {"kernelcache": "j71tap"}}"#).unwrap();
        assert_eq!(
            own.inputs["kc"].location,
            Location::Kernelcache {
                board: Some("j71tap".into()),
                restore: None
            }
        );
    }

    #[test]
    fn missing_data_directory() {
        let e = Catalog::open(Path::new("/nonexistent")).err().unwrap();
        assert_eq!(e.code, Code::NotFound);
        assert!(e.hint.is_some());
    }

    #[test]
    fn reads_boot_chains_and_steps() {
        let (_root, catalog) = sample();
        let data = catalog.board("x1").unwrap().boot_data().unwrap();
        let (name, recipe) = data.sole_chain().unwrap();
        assert_eq!(name, "iboot");
        assert_eq!(recipe.firmware, "1A1");
        assert_eq!(recipe.patch["iBSS"][0].name, "hbootpatcher");
        assert_eq!(data.recipe(recipe).unwrap().ipsw.build, "1A1");
    }

    #[test]
    fn names_the_chain_choice_when_several() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("devices/x");
        fs::create_dir_all(&board).unwrap();
        fs::write(
            board.join("device.toml"),
            "[device]\nname = \"X\"\n[match.dfu]\nchip = 0x8010\nboard = 0x18\n",
        )
        .unwrap();
        fs::write(
            board.join("boot.json"),
            r#"{"schema":2,"device":"Test1,1","firmware":{"1A1":{"version":"1.0","url":"https://e/x.ipsw","bytes":1,"sha256":"00","inputs":{"iBSS":{"ipsw":{"zip":"a"}}}}},
               "chains":{"iboot":[{"firmware":"1A1","patch":{"iBSS":[{"step":"hbootpatcher"}]},"source":"s"}],
                         "iboot-autogo":[{"firmware":"1A1","patch":{"iBSS":[{"step":"iboot32patcher"}]},"source":"s"}]}}"#,
        )
        .unwrap();
        let data = Catalog::open(dir.path())
            .unwrap()
            .board("x")
            .unwrap()
            .boot_data()
            .unwrap();
        let e = data.sole_chain().unwrap_err();
        assert_eq!(e.code, Code::Ambiguous);
        assert!(e.hint.unwrap().contains("iboot, iboot-autogo"));
        assert_eq!(data.chain("iboot-autogo").unwrap().0, "iboot-autogo");
        assert_eq!(data.chain("nope").unwrap_err().code, Code::NotFound);
    }

    #[test]
    fn refuses_a_firmware_recipe_of_another_schema() {
        let recipe = |schema: &str| format!(r#"{{{schema} {IPSW}, "inputs": {{}}, "outputs": []}}"#);
        peripheral_recipe(&recipe(r#""schema": 2,"#)).unwrap();
        for other in [r#""schema": 3,"#, r#""schema": 1,"#, ""] {
            let e = peripheral_recipe(&recipe(other)).unwrap_err();
            assert_eq!(e.code, Code::Unsupported, "{other}");
        }
    }

    #[test]
    fn refuses_other_boot_schema() {
        let (root, catalog) = sample();
        fs::write(
            root.path().join("devices/x1/boot.json"),
            r#"{"schema":3,"firmware":{},"chains":{}}"#,
        )
        .unwrap();
        let e = catalog.board("x1").unwrap().boot_data().unwrap_err();
        assert_eq!(e.code, Code::Unsupported);
    }

    /// Schema 1 is what orchard's main branch writes: the firmware, no chains.
    #[test]
    fn reads_the_firmware_of_a_plain_boot_file() {
        let (root, catalog) = sample();
        fs::write(
            root.path().join("devices/x1/boot.json"),
            r#"{"schema":1,"device":"Test1,1","firmware":[{"ipsw":{"version":"1.0","build":"1A1","url":"https://e/x.ipsw","bytes":1,"sha256":"00"},
               "selected_by":"x","inputs":{"iBSS":{"ipsw":{"zip":"a"},"sha256":"11"}}}],"methods":{}}"#,
        )
        .unwrap();
        let data = catalog.board("x1").unwrap().boot_data().unwrap();
        assert!(data.chains.is_empty());
        assert_eq!(data.firmware["1A1"].ipsw.version, "1.0");
        assert!(data.firmware["1A1"].inputs.contains_key("iBSS"));
        assert!(data.firmware["1A1"].loaded_by_iboot.is_empty());
    }

    /// The inputs iBoot loads as firmware, in the order the file lists them.
    #[test]
    fn reads_what_iboot_loads_as_firmware() {
        let (root, catalog) = sample();
        fs::write(
            root.path().join("devices/x1/boot.json"),
            r#"{"schema":1,"device":"Test1,1","firmware":[{"ipsw":{"version":"1.0","build":"1A1","url":"https://e/x.ipsw","bytes":1,"sha256":"00"},
               "selected_by":"x","inputs":{"iBSS":{"ipsw":{"zip":"a"},"sha256":"11"},"SIO":{"ipsw":{"zip":"b"},"sha256":"22"},"Other":{"ipsw":{"zip":"c"},"sha256":"33"}},
               "loaded_by_iboot":["SIO","Other"]}],"methods":{}}"#,
        )
        .unwrap();
        let data = catalog.board("x1").unwrap().boot_data().unwrap();
        assert_eq!(data.firmware["1A1"].loaded_by_iboot, ["SIO", "Other"]);
    }
}
