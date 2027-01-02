//! Board data from an orchard data directory: `devices/<board>/device.toml`,
//! with the boot recipe in `boot.json` and the peripheral firmware recipe in
//! the file `device.toml` names. The files are read as orchard writes them.
use orchard_cache::{Code, Context, Error, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Catalog {
    root: PathBuf,
    devices: PathBuf,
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
    /// The chip's marketing name on this board where it differs from the
    /// chip file's (`[device] chip_name`): `A12Z` on the 2020 iPad Pros,
    /// whose chip is the A12X's. [`Catalog::board_chip`] applies it.
    pub chip_name: Option<String>,
    /// The device tree's compatible strings for the board (`[device]
    /// dt_compatible`), such as `amzn,amazon-tank`.
    pub dt_compatible: Vec<String>,
    /// Who made the device (`[device] maker`, `apple` when not given): the
    /// Apple-only data (IPSW firmware recipes) is asked of Apple's devices.
    pub maker: String,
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
    /// The system takes the whole storage and the device's own system is
    /// not kept (`[install] whole_device`, false when not given): there is
    /// no split, and nothing to resize.
    pub whole_device: bool,
    dir: PathBuf,
    peripheral_recipe: Option<String>,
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
    /// Which 32-bit m1n1 starts on the chip: `board` where the board's own
    /// build does, and a generic one only if it arms the chip's watchdog by
    /// its chip-id (the A6's iBEC leaves it off, and nothing else brings a
    /// hung start back to iOS); else the generic one stands in where a board
    /// has none.
    #[serde(default)]
    pub m1n1: String,
    /// A MediaTek chip's boot ROM, for the `mediatek-brom` route.
    #[serde(default)]
    pub brom: Option<Brom>,
    /// lk2nd's build for the chip, for the `lk2nd` route: what goes into a
    /// phone's boot partition where none is there yet.
    #[serde(default)]
    pub lk2nd: Option<Lk2nd>,
    /// U-Boot for the chip's phones, for the `u-boot` route: built from its
    /// source by orchard's recipe (`boot/u-boot/build.py`).
    #[serde(default, rename = "u-boot")]
    pub uboot: Option<UBoot>,
}

/// How U-Boot is configured for a chip (`[u-boot]` in the chip file).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UBoot {
    /// The make targets that configure it, in their order.
    pub config: Vec<String>,
    /// Where it unpacks a kernel to: 2 MiB aligned RAM that neither the
    /// firmware nor U-Boot itself uses.
    pub kernel_address: u32,
}

/// A pinned release of lk2nd for a chip (`[lk2nd]` in the chip file): one
/// Android boot image every board on the chip takes, downloaded and checked
/// against its hash.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lk2nd {
    /// lk2nd's release, such as `23.1`.
    pub version: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    /// Where the values come from.
    pub source: String,
}

/// Addresses in a MediaTek chip's boot ROM and its RAM, from the ROM image
/// (`[brom]` in the chip file): what the `mediatek-brom` route starts the
/// preloader with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Brom {
    /// Where the ROM keeps the pointer its register-access command's base
    /// is made from.
    pub register_access: u32,
    /// The watchdog block.
    pub watchdog: u32,
    /// The table of regions SEND_DA loaded, which JUMP_DA starts only
    /// inside of: a count, then entries of start, length, end and
    /// signature length.
    pub da_regions: u32,
    /// The byte that says the loaded code's signature checked out.
    pub da_verified: u32,
    /// The pointer to the configuration that may ask for a region count.
    pub da_config: u32,
    /// The ROM's hand-off routine (Thumb, odd), which fills the boot
    /// argument block it starts a preloader with.
    pub handoff: u32,
    /// That block, which the preloader takes in r4.
    pub boot_arguments: u32,
}

/// How the `mediatek-brom` route starts a board's preloader, and where the
/// board's peripheral firmware lies, from `mediatek.toml` beside its
/// `device.toml`. A board on another route names only the firmware.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mediatek {
    pub schema: u32,
    #[serde(default)]
    pub preloader: Option<Preloader>,
    #[serde(default, rename = "patch")]
    pub patches: Vec<Patch>,
    /// Firmware for the board's peripherals, from the maker's update too.
    #[serde(default)]
    pub firmware: Option<UpdateFirmware>,
}

/// Firmware for the board's peripherals in its maker's update file: files
/// at known places in one member, as that member inflates (an Android
/// update's system image, whose files lie whole in it).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFirmware {
    pub url: String,
    pub size: u64,
    pub member: String,
    /// How the member is compressed where its format is not raw: `brotli`
    /// (Android's `.new.dat.br`), inflated before the offsets are counted.
    #[serde(default)]
    pub compression: Option<String>,
    #[serde(rename = "file")]
    pub files: Vec<UpdateFile>,
}

/// One firmware file: `bytes` bytes at `offset` in the inflated member,
/// installed at `destination` below the firmware root (`lib/firmware/…`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFile {
    pub destination: String,
    /// Where the maker's own system keeps the file; for people.
    pub from: String,
    pub offset: u64,
    pub bytes: u64,
    pub sha256: String,
}

/// The board's Android boot image data, for routes that start Linux as one
/// (lk2nd's fastboot): `android-boot.toml` beside its device.toml.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidBoot {
    pub schema: u32,
    /// Where the board's bootloader loads each part, as mkbootimg's base and offsets.
    pub base: u32,
    pub kernel_offset: u32,
    pub ramdisk_offset: u32,
    pub second_offset: u32,
    pub tags_offset: u32,
    pub page_size: u32,
    /// Kernel arguments the board needs on every start, after the payload's own.
    #[serde(default)]
    pub cmdline: String,
    /// Where the values come from.
    pub source: String,
}

/// Where `orchard install` puts a system on a board whose partition table
/// stays as its maker made it (a phone: Samsung's bootloader follows its
/// PIT): `install.toml` beside its device.toml. The system takes partitions
/// that are there, by their GPT names; nothing else of the table changes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallData {
    pub schema: u32,
    /// The partition the root goes into (ext4 from the release's image).
    pub root: String,
    /// The partition the boot files go into, formatted `boot_fs`; without
    /// one they stay in the root's /boot.
    #[serde(default)]
    pub boot: Option<String>,
    /// The boot partition's filesystem, as the board's bootloader reads it:
    /// `ext2` (lk2nd).
    #[serde(default)]
    pub boot_fs: Option<String>,
    /// What the board's bootloader reads besides the BLS entries:
    /// `extlinux` (lk2nd), which boot-entries writes from them, or `u-boot`:
    /// the newest entry in the `boot_image` partition, beside U-Boot.
    #[serde(default)]
    pub loader: Option<String>,
    /// With `u-boot`: the partition U-Boot is in (Samsung's `BOOT`), which
    /// the installed system writes its kernel into, beside U-Boot.
    #[serde(default)]
    pub boot_image: Option<String>,
    /// Where the values come from.
    pub source: String,
}

/// The board's own preloader: a member of its maker's update file, read
/// with ranges, and the part of it the boot ROM loads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preloader {
    pub url: String,
    pub size: u64,
    pub member: String,
    pub sha256: String,
    /// The image the boot ROM loads: `length` bytes from `offset` in the
    /// member, placed at `load`, entered at `entry`.
    pub offset: u32,
    pub length: u32,
    pub load: u32,
    pub entry: u32,
}

/// A change to the preloader: the bytes at `address` (hexadecimal text)
/// must read `old`, and become `new`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub address: u32,
    pub old: String,
    pub new: String,
    pub why: String,
}

/// How an install writes a board's whole eMMC, from `emmc.toml` beside its
/// `device.toml` (the Fire TV Stick's; orchard docs/bring-up/tank.md).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Emmc {
    pub schema: u32,
    /// The maker's updates whose boot loader the LK payload is for.
    pub chain: Vec<Chain>,
    pub check: EmmcCheck,
    pub payload: EmmcPayload,
    pub sej: Window,
    pub identity: EmmcIdentity,
    pub root: EmmcRoot,
    pub boot: EmmcBoot,
}

/// One maker's update with the boot loader (`lk`, for UBOOT), the secure
/// firmware (`tz`, for TEE1 and TEE2) and, where named, the preloader that
/// goes with them (`preloader`, for boot0 at 0, written last), each a member
/// picked by its SHA-256. Without a preloader the stick's own goes back.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chain {
    pub url: String,
    pub size: u64,
    pub version: String,
    pub lk: String,
    pub lk_sha256: String,
    pub tz: String,
    pub tz_sha256: String,
    #[serde(default)]
    pub preloader: Option<String>,
    #[serde(default)]
    pub preloader_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmmcCheck {
    /// GPT names a known unit has.
    pub partitions: Vec<String>,
    /// How boot0 and boot1 start.
    pub boot0: String,
    pub boot1: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmmcPayload {
    pub offset: u64,
    pub size: u64,
}

/// A register window: base address and size.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub base: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmmcIdentity {
    /// The device tree node of the Bluetooth controller (local-bd-address).
    pub bluetooth: String,
    /// The node of the USB port the Wi-Fi is on, and the Wi-Fi's compatible.
    pub wifi_port: String,
    pub wifi_compatible: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmmcRoot {
    /// The GPT partition the root goes into.
    pub partition: String,
}

/// The installed boot: what starts from the eMMC behind the maker's boot
/// chain (its secure world), unlike the RAM route.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmmcBoot {
    /// The device tree of the boot and recovery images, without `.dtb`
    /// (`mt8127-amazon-tank-tz`); the RAM route keeps the board's own.
    pub dtb: String,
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
    /// The restore image. A Samsung recipe has none: this then holds its
    /// firmware's version (`version`), file name (`build`) and size, no URL
    /// and no hash, and `samsung` the pin.
    pub ipsw: Ipsw,
    /// The pinned firmware on Samsung's server, for a Samsung recipe.
    pub samsung: Option<crate::data::samsung::Pin>,
    pub inputs: BTreeMap<String, Input>,
    pub outputs: Vec<Output>,
    /// Published keys of the firmware's encrypted members, by member: the
    /// system image and kernel of the iOS 8 and 9 restore images.
    pub keys: BTreeMap<String, PublicKey>,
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
    /// Hash-pinned region of a file in the IPSW system volume: of the
    /// recipe's own image, or of another restore image `restore` names (a
    /// part of the dyld cache that a later iOS keeps where it can't be
    /// read at random).
    SystemRange {
        path: String,
        offset: u64,
        bytes: u64,
        restore: Option<Ipsw>,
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
    /// A file of a Samsung firmware: in the system image of one of its
    /// archive's deflated members, decoded from the pinned place.
    Samsung {
        member: String,
        /// Its path in the system image, which the place stands for.
        path: String,
        place: crate::data::samsung_member::Place,
    },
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
                restore,
            } => {
                write!(f, "system file {path}, {bytes} bytes at {offset}")?;
                match restore {
                    Some(ipsw) => write!(f, " in {} {}", ipsw.version, ipsw.build),
                    None => Ok(()),
                }
            }
            Location::Samsung { member, path, .. } => {
                write!(f, "system file {path} of {member}")
            }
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
/// names and per chain the recipes that build that chain's images. Older
/// files also hold what Project Cascadia's loader needed (`loaders`, and in
/// schema 1 the `recovery-autogo` method): no route starts it any more, and
/// it is left out.
#[derive(Debug, Clone)]
pub struct BootData {
    /// Firmware archives by build, such as `12H321`.
    pub firmware: BTreeMap<String, Firmware>,
    /// Chain recipes by chain name, such as `iboot`; each in order of preference.
    pub chains: BTreeMap<String, Vec<ChainRecipe>>,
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
    /// `img3` for a boot image or kernel, `encrcdsa` for a system image.
    pub kind: String,
    pub key: String,
    /// An `img3` key's; a system image has none.
    #[serde(default)]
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

impl PublicKey {
    /// The key of an encrypted system image: its AES-128 key, then the
    /// HMAC key its chunks' IVs are made with.
    pub fn image_key(&self) -> Result<[u8; orchard_formats::encrcdsa::KEY]> {
        orchard_formats::crypto::hex(&self.key)
            .ok()
            .and_then(|key| key.try_into().ok())
            .filter(|_| {
                self.kind == "encrcdsa" && self.iv.is_empty() && !self.source.trim().is_empty()
            })
            .ok_or_else(|| {
                Error::new(
                    Code::Format,
                    "invalid public system image key (values suppressed)",
                )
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
            keys: firmware.keys.clone(),
            samsung: None,
        })
    }
}

impl Catalog {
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
        })
    }

    /// Board names, sorted.
    pub fn boards(&self) -> Result<Vec<String>> {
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

    /// The board a running system names: the board's own name, Apple's
    /// target name (`n42ap`), or one of its device tree's compatible strings
    /// (`amzn,amazon-tank`), as an install system takes it from its tree.
    pub fn board_reported(&self, reported: &str) -> Result<Board> {
        let name = reported.strip_prefix("apple,").unwrap_or(reported);
        if let Ok(board) = self.board(name) {
            return Ok(board);
        }
        if let Some(board) = name.strip_suffix("ap").and_then(|n| self.board(n).ok()) {
            return Ok(board);
        }
        self.boards()?
            .into_iter()
            .filter_map(|n| self.board(&n).ok())
            .find(|b| b.dt_compatible.iter().any(|c| c == reported))
            .ok_or_else(|| Error::new(Code::NotFound, format!("no board of the data is named {reported}")))
    }

    pub fn board(&self, name: &str) -> Result<Board> {
        let dir = self.devices.join(name);
        if name.contains(['/', '\\']) || !dir.join("device.toml").is_file() {
            return Err(Error::new(Code::NotFound, "no such board in the data").context(name));
        }
        load(name, &dir).context(dir.join("device.toml").display())
    }

    /// The chip of `board`, named as the board names it (`[device]
    /// chip_name`) where it does: what a user is shown of the chip.
    pub fn board_chip(&self, board: &Board) -> Result<Chip> {
        let mut chip = self.chip(board.chip)?;
        if let Some(name) = &board.chip_name {
            chip.name = name.clone();
        }
        Ok(chip)
    }

    /// The chip with this CPID.
    pub fn chip(&self, cpid: u32) -> Result<Chip> {
        let dir = self.root.join("chips");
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
        let text = std::fs::read_to_string(&path).context(path.display())?;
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
    /// Whether the board data has the board's boot data (`boot.json`): the
    /// Apple firmware its patched iBoot is made from.
    pub fn has_boot_data(&self) -> bool {
        self.dir.join("boot.json").is_file()
    }

    /// Whether one firmware of the board's boot data names every one of
    /// these inputs (`RestoreRamDisk`, `RestoreKernelCache`).
    pub fn names_inputs(&self, names: &[&str]) -> bool {
        self.boot_data().is_ok_and(|data| data.firmware.values().any(|firmware| names.iter().all(|name| firmware.inputs.contains_key(*name))))
    }

    /// The board's boot data, read from `boot.json`.
    pub fn boot_data(&self) -> Result<BootData> {
        let path = self.dir.join("boot.json");
        let text = std::fs::read_to_string(&path).context(path.display())?;
        boot_data(&text).context(path.display())
    }

    /// How the `mediatek-brom` route starts the board's preloader, and the
    /// firmware from its maker's update, from `mediatek.toml`.
    pub fn mediatek(&self) -> Result<Mediatek> {
        let path = self.dir.join("mediatek.toml");
        if !path.is_file() {
            return Err(Error::new(Code::NotFound, "the board's data has no mediatek.toml").context(&self.name));
        }
        let text = std::fs::read_to_string(&path).context(path.display())?;
        let data: Mediatek = toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned())).context(path.display())?;
        if data.schema != 1 {
            return Err(Error::new(Code::Format, format!("schema {} is newer than this orchard reads", data.schema)).context(path.display()));
        }
        for update in data.firmware.iter() {
            if let Some(compression) = &update.compression {
                if compression != "brotli" {
                    return Err(Error::new(Code::Format, format!("firmware compression {compression} is not one orchard reads")).context(path.display()));
                }
            }
        }
        for file in data.firmware.iter().flat_map(|f| &f.files) {
            let safe = file.destination.strip_prefix("lib/firmware/").is_some_and(|rest| !rest.is_empty() && rest.split('/').all(|p| !p.is_empty() && p != "." && p != ".."));
            if !safe || file.bytes == 0 || file.offset.checked_add(file.bytes).is_none() {
                return Err(Error::new(Code::Format, format!("firmware file {} is no file below lib/firmware", file.destination)).context(path.display()));
            }
        }
        Ok(data)
    }

    /// Where an install goes on a board whose table stays (`install.toml`),
    /// or None for a board whose installer plans its own partitions.
    pub fn install_data(&self) -> Result<Option<InstallData>> {
        let path = self.dir.join("install.toml");
        if !path.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&path).context(path.display())?;
        let data: InstallData = toml::from_str(&text)
            .map_err(|e| Error::new(Code::Format, e.message().to_owned()))
            .context(path.display())?;
        if data.schema != 1 {
            return Err(Error::new(
                Code::Format,
                format!("schema {} is newer than this orchard reads", data.schema),
            )
            .context(path.display()));
        }
        let bad = |what: String| Err(Error::new(Code::Format, what).context(path.display()));
        match (data.boot.as_deref(), data.boot_fs.as_deref()) {
            (Some(_), Some("ext2")) | (None, None) => {}
            (Some(_), other) => return bad(format!("boot_fs {other:?} is not ext2")),
            (None, Some(_)) => return bad("boot_fs without a boot partition".into()),
        }
        match (data.loader.as_deref(), data.boot_image.as_deref()) {
            (None | Some("extlinux"), None) => {}
            (Some("u-boot"), Some(_)) if data.boot.is_none() => {}
            (Some("u-boot"), _) => {
                return bad("loader u-boot needs a boot_image partition and no boot partition".into())
            }
            (_, Some(_)) => return bad("boot_image without loader u-boot".into()),
            (other, None) => return bad(format!("loader {other:?} is not extlinux or u-boot")),
        }
        if data.boot_image.as_deref() == Some(data.root.as_str()) {
            return bad("root and boot_image are the same partition".into());
        }
        if data.boot.as_deref() == Some(data.root.as_str()) {
            return bad("root and boot are the same partition".into());
        }
        Ok(Some(data))
    }

    /// The board's Android boot image data (`android-boot.toml`).
    pub fn android_boot(&self) -> Result<AndroidBoot> {
        let path = self.dir.join("android-boot.toml");
        if !path.is_file() {
            return Err(Error::new(
                Code::NotFound,
                "the board's data has no android-boot.toml for a fastboot route",
            )
            .context(&self.name));
        }
        let text = std::fs::read_to_string(&path).context(path.display())?;
        let data: AndroidBoot = toml::from_str(&text)
            .map_err(|e| Error::new(Code::Format, e.message().to_owned()))
            .context(path.display())?;
        if data.schema != 1 {
            return Err(Error::new(
                Code::Format,
                format!("schema {} is newer than this orchard reads", data.schema),
            )
            .context(path.display()));
        }
        Ok(data)
    }

    /// How an install writes the board's whole eMMC (`emmc.toml`); NotFound
    /// for a board without one.
    pub fn emmc(&self) -> Result<Emmc> {
        let path = self.dir.join("emmc.toml");
        if !path.is_file() {
            return Err(Error::new(Code::NotFound, "the board's data has no emmc.toml: no install writes its whole eMMC").context(&self.name));
        }
        let text = std::fs::read_to_string(&path).context(path.display())?;
        let data: Emmc = toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned())).context(path.display())?;
        if data.schema != 1 {
            return Err(Error::new(Code::Format, format!("schema {} is newer than this orchard reads", data.schema)).context(path.display()));
        }
        let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if let Some(bad) = data.chain.iter().find(|c| !hex(&c.lk_sha256) || !hex(&c.tz_sha256) || !c.url.starts_with("https://")) {
            return Err(Error::new(Code::Format, format!("the update {} needs an https URL and SHA-256s", bad.version)).context(path.display()));
        }
        if data.payload.offset % 512 != 0 || data.payload.size % 512 != 0 || data.payload.size == 0 {
            return Err(Error::new(Code::Format, "the payload's place in boot0 is not whole blocks").context(path.display()));
        }
        // A file name, as boot-entries takes it (no path, no `.dtb`).
        if data.boot.dtb.is_empty() || data.boot.dtb.ends_with(".dtb") || !data.boot.dtb.bytes().all(|b| b.is_ascii_alphanumeric() || b"._,+-".contains(&b)) {
            return Err(Error::new(Code::Format, "the installed boot's dtb is no device tree name").context(path.display()));
        }
        Ok(data)
    }

    /// Whether the board has a peripheral firmware recipe.
    pub fn has_peripheral_recipe(&self) -> bool {
        self.peripheral_recipe.is_some()
    }

    pub fn recipe(&self, kind: Kind) -> Result<Recipe> {
        match kind {
            Kind::Boot => {
                let data = self.boot_data()?;
                // Data that names the firmware and no chains: that firmware.
                if let (true, Some(firmware)) = (data.chains.is_empty(), data.firmware.values().next()) {
                    return Ok(Recipe { ipsw: firmware.ipsw.clone(), inputs: firmware.inputs.clone(), outputs: Vec::new(), keys: firmware.keys.clone(), samsung: None });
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
                let path = self.dir.join(&file);
                let text = std::fs::read_to_string(&path).context(path.display())?;
                peripheral_recipe(&text).context(path.display())
            }
        }
    }

    /// The phone's own files its peripheral recipe lists (`unit`), which
    /// only an install copies, from the phone itself; None without any.
    pub fn unit_firmware(&self) -> Result<Option<crate::unit_firmware::Unit>> {
        let Some(file) = self.peripheral_recipe.clone() else { return Ok(None) };
        let path = self.dir.join(&file);
        let text = std::fs::read_to_string(&path).context(path.display())?;
        crate::unit_firmware::parse(&text).context(path.display())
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
    install: InstallSection,
}

#[derive(Deserialize, Default)]
struct InstallSection {
    #[serde(default)]
    whole_device: bool,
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
    chip_name: Option<String>,
    #[serde(default)]
    dt_compatible: Vec<String>,
    maker: Option<String>,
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

fn load(name: &str, dir: &Path) -> Result<Board> {
    let text = std::fs::read_to_string(dir.join("device.toml"))?;
    let file: DeviceFile =
        toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned()))?;
    Ok(Board {
        name: name.to_owned(),
        display_name: file.device.name,
        products: file.device.apple_products,
        chip: file.matching.dfu.chip,
        board: file.matching.dfu.board,
        chip_name: file.device.chip_name,
        dt_compatible: file.device.dt_compatible,
        maker: file.device.maker.unwrap_or_else(|| "apple".into()),
        status: file.support.status,
        platform: file.kernel.platform,
        dtb: file.kernel.dtb,
        features: file
            .features
            .into_iter()
            .filter_map(|(k, v)| Some((k, v.as_str()?.to_owned())))
            .collect(),
        entries: file.boot.entries,
        whole_device: file.install.whole_device,
        dir: dir.to_owned(),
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
    Ok(BootData { firmware, chains: BTreeMap::new() })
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
    Ok(BootData { firmware, chains })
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
    ipsw: Option<Ipsw>,
    /// In place of `ipsw`: a firmware on Samsung's server.
    samsung: Option<crate::data::samsung::Pin>,
    inputs: BTreeMap<String, InputFile>,
    #[serde(default)]
    outputs: Vec<OutputFile>,
    #[serde(default)]
    keys: BTreeMap<String, PublicKey>,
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
    ipsw: Option<InputLocation>,
    samsung: Option<SamsungInputFile>,
    sha256: Option<String>,
}

/// Where a Samsung recipe's input is: a file of the system image in an
/// archive member, and the place its bytes are decoded from.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SamsungInputFile {
    member: String,
    system: String,
    bit: u64,
    out: u64,
    ranges: Vec<(u64, u64)>,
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
    let ipsw = match (input.ipsw, input.samsung) {
        (Some(ipsw), None) => ipsw,
        (None, Some(samsung)) => {
            // Its bytes are only known by their hash.
            if input.sha256.is_none() || samsung.ranges.is_empty() {
                return Err(Error::new(
                    Code::Format,
                    "a Samsung input needs its sha256 and its ranges",
                )
                .context(format!("input {name}")));
            }
            let location = Location::Samsung {
                member: samsung.member,
                path: samsung.system,
                place: crate::data::samsung_member::Place {
                    bit: samsung.bit,
                    out: samsung.out,
                    ranges: samsung.ranges,
                },
            };
            return Ok((
                name,
                Input {
                    location,
                    sha256: input.sha256,
                },
            ));
        }
        _ => {
            return Err(
                Error::new(Code::Format, "needs exactly one of ipsw and samsung")
                    .context(format!("input {name}")),
            )
        }
    };
    let InputLocation {
        zip,
        rootfs,
        range,
        kernelcache,
        restore,
    } = ipsw;
    let kernelcache = match kernelcache {
        None | Some(KernelcacheFile::Own(false)) => None,
        Some(KernelcacheFile::Own(true)) => Some(None),
        Some(KernelcacheFile::Board(board)) => Some(Some(board)),
    };
    // Another restore image than the recipe's: for an archive member, a
    // named board's kernel or a range of a system file, and the input pinned
    // (orchard's recipe.supported).
    if restore.is_some()
        && (input.sha256.is_none()
            || !(zip.is_some()
                || matches!(kernelcache, Some(Some(_)))
                || (rootfs.is_some() && range.is_some())))
    {
        return Err(Error::new(
            Code::Format,
            "an input from another restore image needs its sha256 and a member, board or file range",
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
                    restore,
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
        let inputs: BTreeMap<String, Input> = self
            .inputs
            .into_iter()
            .map(convert_input)
            .collect::<Result<_>>()?;
        let outputs = self
            .outputs
            .into_iter()
            .map(OutputFile::into_output)
            .collect::<Result<_>>()?;
        let ipsw = match (self.ipsw, &self.samsung) {
            (Some(ipsw), None) => ipsw,
            (None, Some(pin)) => Ipsw {
                version: pin.version.clone(),
                build: pin.file.clone(),
                url: String::new(),
                size: pin.bytes,
                sha256: String::new(),
            },
            _ => {
                return Err(Error::new(
                    Code::Format,
                    "a recipe names exactly one of ipsw and samsung",
                ))
            }
        };
        let samsung_inputs = inputs
            .values()
            .filter(|i| matches!(i.location, Location::Samsung { .. }))
            .count();
        let all = if self.samsung.is_some() {
            inputs.len()
        } else {
            0
        };
        if samsung_inputs != all {
            return Err(Error::new(
                Code::Format,
                "a Samsung recipe's inputs, and only its, are Samsung files",
            ));
        }
        Ok(Recipe {
            ipsw,
            inputs,
            outputs,
            keys: self.keys,
            samsung: self.samsung,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// An older boot.json with Project Cascadia's loader's addresses
    /// (`loaders.cascadia`) reads as one without them.
    #[test]
    fn an_older_boot_files_cascadia_loader_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        board(dir.path(), "x", 0x8942, 0x0a, false);
        let text = boot_json("Test1,10");
        let older = format!(
            "{},{}}}",
            text.trim_end().strip_suffix('}').unwrap(),
            r#""loaders":{"cascadia":{"load_address":"0x80000000","kernel_offset":"0x8000","source":"test"}}"#
        );
        fs::write(dir.path().join("devices/x/boot.json"), older).unwrap();
        let data = Catalog::open(dir.path()).unwrap().board("x").unwrap().boot_data().unwrap();
        assert_eq!(data.chains.keys().collect::<Vec<_>>(), ["iboot"]);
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
    fn a_board_names_its_chip_where_it_says_so() {
        let (root, catalog) = sample();
        board(root.path(), "x3", 0x8010, 0x0c, false);
        let file = root.path().join("devices/x3/device.toml");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(
            &file,
            text.replace("[match.dfu]", "chip_name = \"A10X\"\n[match.dfu]"),
        )
        .unwrap();
        let named = catalog.board("x3").unwrap();
        assert_eq!(named.chip_name.as_deref(), Some("A10X"));
        let chip = catalog.board_chip(&named).unwrap();
        assert_eq!((chip.name.as_str(), chip.soc.as_str()), ("A10X", "t8010"));
        // A board that names none shows the chip file's name.
        let plain = catalog.board("x1").unwrap();
        assert_eq!(plain.chip_name, None);
        assert_eq!(catalog.board_chip(&plain).unwrap().name, "A10");
    }

    #[test]
    fn install_data_names_the_partitions_a_system_takes_where_the_table_stays() {
        let (root, catalog) = sample();
        assert_eq!(catalog.board("x1").unwrap().install_data().unwrap(), None);
        let file = root.path().join("devices/x1/install.toml");
        fs::write(
            &file,
            "schema = 1\nroot = \"userdata\"\nboot = \"cache\"\nboot_fs = \"ext2\"\nloader = \"extlinux\"\nsource = \"test\"\n",
        )
        .unwrap();
        let data = catalog
            .board("x1")
            .unwrap()
            .install_data()
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                data.root.as_str(),
                data.boot.as_deref(),
                data.boot_fs.as_deref(),
                data.loader.as_deref()
            ),
            ("userdata", Some("cache"), Some("ext2"), Some("extlinux"))
        );
        for bad in [
            "schema = 1\nroot = \"userdata\"\nboot = \"cache\"\nboot_fs = \"vfat\"\nsource = \"t\"\n",
            "schema = 1\nroot = \"userdata\"\nboot = \"cache\"\nsource = \"t\"\n",
            "schema = 1\nroot = \"userdata\"\nboot = \"userdata\"\nboot_fs = \"ext2\"\nsource = \"t\"\n",
            "schema = 1\nroot = \"userdata\"\nloader = \"grub\"\nsource = \"t\"\n",
            "schema = 2\nroot = \"userdata\"\nsource = \"t\"\n",
            "schema = 1\nroot = \"userdata\"\nsize = 3\nsource = \"t\"\n",
        ] {
            fs::write(&file, bad).unwrap();
            assert_eq!(
                catalog.board("x1").unwrap().install_data().unwrap_err().code,
                Code::Format,
                "{bad}"
            );
        }
    }

    #[test]
    fn mediatek_data_may_name_firmware_without_a_preloader() {
        let (root, catalog) = sample();
        let file = root.path().join("devices/x1/mediatek.toml");
        let firmware = |compression: &str| {
            format!(
                "schema = 1\n[firmware]\nurl = \"https://example.org/update.bin\"\nsize = 10\nmember = \"vendor.new.dat.br\"\ncompression = \"{compression}\"\n\
                 [[firmware.file]]\ndestination = \"lib/firmware/x.bin\"\nfrom = \"/vendor/firmware/x.bin\"\noffset = 0\nbytes = 1\nsha256 = \"aa\"\n"
            )
        };
        fs::write(&file, firmware("brotli")).unwrap();
        let data = catalog.board("x1").unwrap().mediatek().unwrap();
        assert_eq!(data.preloader, None);
        assert_eq!(
            data.firmware.unwrap().compression.as_deref(),
            Some("brotli")
        );
        fs::write(&file, firmware("zstd")).unwrap();
        assert_eq!(
            catalog.board("x1").unwrap().mediatek().unwrap_err().code,
            Code::Format
        );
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
    fn a_chip_names_its_pinned_lk2nd() {
        let (root, catalog) = sample();
        assert_eq!(catalog.chip(0x8010).unwrap().lk2nd, None);
        let lk2nd = "[lk2nd]\nversion = \"23.1\"\nurl = \"https://example.org/lk2nd-msm8974.img\"\nsize = 329744\nsha256 = \"dee885042b96a774889ca1498d20802bd6abd51684a7bbaaedde39d104b6c80c\"\nsource = \"test\"\n";
        fs::write(
            root.path().join("chips/q1.toml"),
            format!("cpid = 194\nname = \"MSM8974 Pro\"\nsoc = \"msm8974pro\"\n{lk2nd}"),
        )
        .unwrap();
        let chip = Catalog::open(root.path()).unwrap().chip(194).unwrap();
        let pinned = chip.lk2nd.unwrap();
        assert_eq!((pinned.version.as_str(), pinned.size), ("23.1", 329744));
        // A field it doesn't know is refused, not ignored.
        fs::write(
            root.path().join("chips/q1.toml"),
            format!("cpid = 194\nname = \"MSM8974 Pro\"\nsoc = \"msm8974pro\"\n{lk2nd}partition = \"BOOT\"\n"),
        )
        .unwrap();
        assert!(Catalog::open(root.path()).unwrap().chip(194).is_err());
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
        // Pinned, and never a whole system file of another image.
        for refused in [
            format!(r#"{{"ipsw": {{"zip": "Firmware/agx/armfw_g11p.im4p", {restore}}}}}"#),
            format!(r#"{{"ipsw": {{"rootfs": "usr/sbin/BlueTool", {restore}}}, "sha256": "dd"}}"#),
        ] {
            let e = recipe(&refused).unwrap_err();
            assert_eq!(e.code, Code::Format);
            assert!(e.message.contains("needs its sha256 and a member, board"), "{}", e.message);
        }
        // A range of one is: what holds it is all that is fetched.
        let read = recipe(&format!(
            r#"{{"ipsw": {{"rootfs": "System/cache", "range": [4096, 168], {restore}}}, "sha256": "dd"}}"#
        ))
        .unwrap();
        let Location::SystemRange { restore: Some(image), .. } = &read.inputs["gfx"].location else {
            panic!("not a range in another image");
        };
        assert_eq!(image.build, "21B91");
        assert_eq!(
            read.inputs["gfx"].location.to_string(),
            "system file System/cache, 168 bytes at 4096 in 17.1.1 21B91"
        );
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
                bytes: 168,
                restore: None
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
            assert!(e.message.contains("needs its sha256 and a member, board"), "{}", e.message);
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

    /// orchard's devices/tank/emmc.toml, as it is (2026-12-23).
    const TANK_EMMC: &str = r#"schema = 1
chain = []
[check]
partitions = ["UBOOT", "TEE1", "TEE2", "boot", "recovery", "MISC", "userdata"]
boot0 = "EMMC_BOOT"
boot1 = "beefdeed"
[payload]
offset = 0x80000
size = 0x80000
[sej]
base = 0x1000a000
size = 0x60
[identity]
bluetooth = "/soc/serial@11003000/bluetooth"
wifi_port = "/soc/usb@11270000"
wifi_compatible = "usb a5c,bd27"
[root]
partition = "userdata"
[boot]
dtb = "mt8127-amazon-tank-tz"
"#;

    fn emmc_board(text: &str) -> Result<Emmc> {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("devices/x");
        fs::create_dir_all(&board).unwrap();
        fs::write(board.join("device.toml"), "[device]\nname = \"X\"\n[match.dfu]\nchip = 0x8127\nboard = 0\n").unwrap();
        fs::write(board.join("emmc.toml"), text).unwrap();
        Catalog::open(dir.path()).unwrap().board("x").unwrap().emmc()
    }

    #[test]
    fn reads_a_whole_emmc_install_and_its_updates() {
        let emmc = emmc_board(TANK_EMMC).unwrap();
        assert!(emmc.chain.is_empty());
        assert_eq!((emmc.payload.offset, emmc.sej.base), (0x80000, 0x1000_a000));
        assert_eq!(emmc.root.partition, "userdata");
        assert_eq!(emmc.boot.dtb, "mt8127-amazon-tank-tz");
        let sha = "ab".repeat(32);
        let one = TANK_EMMC.replace("chain = []\n", "")
            + &format!("[[chain]]\nurl = \"https://e/u.bin\"\nsize = 1\nversion = \"5.2.6.0\"\nlk = \"images/lk.bin\"\nlk_sha256 = \"{sha}\"\ntz = \"images/tz.img\"\ntz_sha256 = \"{sha}\"\n");
        assert_eq!(emmc_board(&one).unwrap().chain[0].lk, "images/lk.bin");
        assert_eq!(emmc_board(&one.replace("https://", "http://")).unwrap_err().code, Code::Format);
        assert_eq!(emmc_board(&TANK_EMMC.replace("offset = 0x80000", "offset = 0x80001")).unwrap_err().code, Code::Format);
        assert_eq!(emmc_board(&TANK_EMMC.replace("schema = 1", "schema = 2")).unwrap_err().code, Code::Format);
        assert_eq!(emmc_board(&(TANK_EMMC.to_owned() + "stray = 1\n")).unwrap_err().code, Code::Format);
        assert_eq!(emmc_board(&TANK_EMMC.replace("-tz\"", "-tz.dtb\"")).unwrap_err().code, Code::Format);
        assert_eq!(emmc_board(&TANK_EMMC.replace("mt8127-amazon-tank-tz", "../x")).unwrap_err().code, Code::Format);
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
                         "iboot-other":[{"firmware":"1A1","patch":{"iBSS":[{"step":"iboot32patcher"}]},"source":"s"}]}}"#,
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
        assert!(e.hint.unwrap().contains("iboot, iboot-other"));
        assert_eq!(data.chain("iboot-other").unwrap().0, "iboot-other");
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

    /// Before Project Cascadia's route was removed, `methods` held its
    /// iBEC's addresses (`recovery-autogo`); after, it is empty or gone.
    /// Every form reads, and makes no chain.
    #[test]
    fn a_plain_boot_files_methods_are_left_out() {
        let (root, catalog) = sample();
        let firmware = r#""firmware":[{"ipsw":{"version":"1.0","build":"1A1","url":"https://e/x.ipsw","bytes":1,"sha256":"00"},
               "selected_by":"x","inputs":{"iBSS":{"ipsw":{"zip":"a"},"sha256":"11"}}}]"#;
        for methods in [
            r#","methods":{"recovery-autogo":{"build":"1A1","autogo_hook":"0x1000","source":"s"}}"#,
            r#","methods":{}"#,
            "",
        ] {
            fs::write(root.path().join("devices/x1/boot.json"), format!(r#"{{"schema":1,"device":"Test1,1",{firmware}{methods}}}"#)).unwrap();
            let data = catalog.board("x1").unwrap().boot_data().unwrap();
            assert!(data.chains.is_empty(), "{methods}");
            assert!(data.firmware.contains_key("1A1"), "{methods}");
        }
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

    /// `[install] whole_device`: a board whose system takes all of its
    /// storage says so; every other board reads as before, without it.
    #[test]
    fn reads_whether_the_system_takes_the_whole_device() {
        let dir = tempfile::tempdir().unwrap();
        board(dir.path(), "x", 0x8127, 0, false);
        board(dir.path(), "y", 0x8960, 0x04, false);
        let file = dir.path().join("devices/x/device.toml");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, format!("{text}[install]\nwhole_device = true  # the device's own system is not kept\n")).unwrap();
        let catalog = Catalog::open(dir.path()).unwrap();
        assert!(catalog.board("x").unwrap().whole_device);
        assert!(!catalog.board("y").unwrap().whole_device);
    }

    /// A Samsung recipe: the firmware on Samsung's server, and inputs placed
    /// in one of its members, each pinned.
    #[test]
    fn reads_a_samsung_recipe() {
        const SAMSUNG: &str = r#""samsung": {"model": "SM-X1", "region": "DBT", "version": "A/B/C/A",
            "file": "SM-X1_1_fac.zip.enc4", "bytes": 1000}"#;
        let input = |extra: &str| {
            format!(
                r#"{{"samsung": {{"member": "AP.tar.md5", "system": "etc/a.txt", "bit": 9, "out": 2,
                   "ranges": [[4, 3]]}}, "device": "/system/etc/a.txt"{extra}}}"#
            )
        };
        let recipe = |head: &str, input: &str| {
            format!(
                r#"{{"schema": 2, "device": "SM-X1", {head}, "inputs": {{"a.txt": {input}}},
                   "outputs": [{{"destination": "lib/firmware/a.txt", "sha256": "aa",
                   "steps": [{{"step": "copy@1", "input": "a.txt"}}]}}]}}"#
            )
        };
        let pinned = input(r#", "sha256": "aa""#);
        let r = peripheral_recipe(&recipe(SAMSUNG, &pinned)).unwrap();
        let pin = r.samsung.as_ref().unwrap();
        assert_eq!((pin.model.as_str(), pin.bytes), ("SM-X1", 1000));
        assert_eq!(
            (r.ipsw.build.as_str(), r.ipsw.size),
            ("SM-X1_1_fac.zip.enc4", 1000)
        );
        match &r.inputs["a.txt"].location {
            Location::Samsung {
                member,
                path,
                place,
            } => {
                assert_eq!(
                    (member.as_str(), path.as_str()),
                    ("AP.tar.md5", "etc/a.txt")
                );
                assert_eq!(
                    (place.bit, place.out, place.ranges.clone()),
                    (9, 2, vec![(4, 3)])
                );
            }
            other => panic!("{other}"),
        }
        // Unpinned, without a Samsung firmware, or beside an IPSW: refused.
        assert!(peripheral_recipe(&recipe(SAMSUNG, &input(""))).is_err());
        assert!(peripheral_recipe(&recipe(IPSW, &pinned)).is_err());
        assert!(peripheral_recipe(&recipe(&format!("{SAMSUNG}, {IPSW}"), &pinned)).is_err());
        assert!(peripheral_recipe(&recipe(
            SAMSUNG,
            r#"{"ipsw": {"zip": "a"}, "sha256": "aa"}"#
        ))
        .is_err());
    }
}
