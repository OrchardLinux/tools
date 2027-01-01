//! Boot firmware preparation, driven by a board's boot chain.
//!
//! A chain's recipe (`boot.json`) gives, per stage, the ordered patch steps
//! that turn the firmware's boot images into the files the chain loads. The
//! chip's image format decides how each stage is decoded and wrapped and which
//! surrounding files are made: IMG4 for the 64-bit chips (the `iboot` chain),
//! patched ARM32 IMG3 for the 32-bit ones.
//!
//! The files are built in memory and kept in the cache, found again by
//! everything they are made from. A build that is cached needs neither the
//! firmware nor its keys.
mod patcher;

use crate::catalog::{Board, BootStep, Catalog, Location, Recipe};
use crate::data::{firmware::Inputs, firmware_keys::Keys};
use crate::firmware_build::{self, Boot, Written};
use orchard_cache::store::{self, Key as CacheKey, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::crypto::{self, Key};
use orchard_formats::{iboot, img3, img4};
use patcher::Patcher;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;

const MAX_IMAGE: u64 = 64 << 20;
const MAX_MANIFEST: u64 = 1 << 20;
/// A 32-bit restore ramdisk; real ones are 20 to 60 MiB.
const MAX_RAMDISK: u64 = 256 << 20;
/// The inputs that are Apple's restore system in a board's firmware.
const RESTORE_RAMDISK: &str = "RestoreRamDisk";
const RESTORE_KERNEL: &str = "RestoreKernelCache";
/// The program launchd starts in a 32-bit restore ramdisk, which drives
/// Apple's restore. Ours takes its place (ramdisk/arm32/resize.c).
pub const RESTORED: &str = "usr/local/bin/restored_external";

/// What a 32-bit iBEC is sent to start Apple's restore system, each an
/// IMG3 file that is not encrypted ([`Plan::img3_restore`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restore32 {
    pub ramdisk: Vec<u8>,
    pub devicetree: Vec<u8>,
    pub kernel: Vec<u8>,
}
/// The boot arguments iBoot32Patcher writes, as Project Cascadia's build
/// scripts pass them.
const BOOTARGS: &str = "cs_enforcement_disable=1 debug=0x14";

/// The 32-bit iBoot's boot arguments: [`BOOTARGS`], or, experimentally,
/// `ORCHARD_IBOOT32_BOOTARGS`, such as a ramdisk boot's. The patched iBoot
/// gives the kernel exactly this string, so a ramdisk's names `rd=md0`.
fn boot_args32() -> String {
    std::env::var("ORCHARD_IBOOT32_BOOTARGS").unwrap_or_else(|_| BOOTARGS.into())
}
/// The boot arguments the anchor patcher writes into an A12 or A12X iBSS. Project
/// Cascadia's `devices/a12/boot/prepare-device-bootset.py` also passes `-v`,
/// which makes iBoot hand m1n1 a verbose boot (`video.display` 0). No other
/// chip's route asks for that, so this one does not either.
const ANCHOR_BOOTARGS: &str = "wdt=-1";
/// The chip IM4M manifests, keyed by chip id (`0x8010`) with their SHA-256.
/// They are Apple-signed, so not part of this repository or the binary: an
/// IMG4 chain downloads its chip's from remote_boot (BSD-3-Clause) at a pinned
/// commit the first time it is built, into the cache.
const MANIFEST_BASE: &str =
    "https://raw.githubusercontent.com/HoolockLinux/remote_boot/e254a58b7d7c68c9e34a407a0beb0aab4861a6b6/im4m";
const MANIFESTS: &[(&str, &str)] = &[
    ("0x7000", "bc798a6f127d645f7b8d9ac1ddd725e901a9342b1663c11b6ceb60f1ff36f1c5"),
    ("0x7001", "bc798a6f127d645f7b8d9ac1ddd725e901a9342b1663c11b6ceb60f1ff36f1c5"),
    ("0x8000", "0b8dea8a14932afb7097705d9201d769e811ef1b493c086a8e7c5ccb8ebbbc84"),
    ("0x8001", "a28396fde17bab9e18b33f0782879b9a989460c7977e68472c262e36e7d57664"),
    ("0x8003", "ae3d2633d886825927fcb2461f157f21447971d354809c6c5dcedbc2f3c201e5"),
    ("0x8010", "ba24320ab1bd9428a9243a7beac2502e8d8f6753b0afb9e195a0d9d5b1ee596c"),
    ("0x8011", "ba24320ab1bd9428a9243a7beac2502e8d8f6753b0afb9e195a0d9d5b1ee596c"),
    ("0x8012", "451419d4b5401dd0452731e0112fb63776d74fca8b26c1a9e78ead8af0f6fd70"),
    ("0x8015", "f60f1a7e963a6b42ee534fc8ebafd4eb6e16762e647fe38aa3a7b87da0fc3479"),
    ("0x8960", "ccc6974b5e61e5c54159feed8f1fee2119958232bad457c5e74694de46e58e0a"),
];
/// Chips with no manifest of their own in that set: their patched iBSS takes
/// any (`any_manifest`), so they are wrapped with another chip's.
const BORROWED_MANIFESTS: &[(&str, &str)] = &[
    ("0x8020", "0x8015"),
    ("0x8027", "0x8015"),
    ("0x8030", "0x8015"),
];
/// The chips whose manifest in that set names no trust cache (`rtsc`), and
/// the chip whose manifest a restore ramdisk's trust cache goes with instead.
/// The A7's iBEC otherwise skips the trust cache without a word and `bootx`
/// loads the installed system's from the storage, with which the kernel
/// refuses the ramdisk's libSystem. The iBEC takes a second manifest only
/// with [`iboot::manifest_lock`] patched, the step [`ANY_MANIFEST`].
const TRUST_CACHE_MANIFESTS: &[(u32, u32)] = &[(0x8960, 0x7000)];
const ANY_MANIFEST: &str = "ibec-any-manifest";
const MANIFEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The number of the build code, part of what a built set is cached under.
/// Raise it with every change to how an image is made here or in `formats`
/// (decoding, patch steps, the trampoline, wrapping, the list of files), so
/// that nothing built by older code is taken from the cache.
const BUILD: u32 = 5;

/// The empty trust cache iBoot is given before the kernelcache: version 1, a
/// UUID, no entries (remote_boot's `empty_trustcache.bin`, byte for byte).
const TRUST_CACHE: &[u8] = &[
    0x01, 0x00, 0x00, 0x00, // version
    0x6e, 0x17, 0x68, 0x17, 0x88, 0x2d, 0x44, 0x40, 0x83, 0xb6, 0xf3, 0x22, 0x06, 0xbc, 0x4f, 0x17, // uuid
    0x00, 0x00, 0x00, 0x00, // entries
];

/// A chain's built files, each with the name the recipe's `outputs` use.
pub type Images = Vec<(String, Vec<u8>)>;

/// What the cache keeps for a built recipe: the files' names, each with the
/// hash its bytes are cached under.
#[derive(Serialize, Deserialize)]
struct Index {
    files: Vec<(String, String)>,
}

/// The manifest to wrap a restore ramdisk's trust cache with on a chip whose
/// own names none; `None` where the chip's own does.
pub fn trust_cache_manifest(chip: u32, store: &Store) -> Result<Option<Vec<u8>>> {
    match TRUST_CACHE_MANIFESTS.iter().find(|(c, _)| *c == chip) {
        Some((_, from)) => pinned_manifest(*from, store).map(Some),
        None => Ok(None),
    }
}

/// The files cached for `key`, when all of them are there and intact.
/// The pinned IM4M manifest for a chip: from the cache, else downloaded from
/// remote_boot and checked against its SHA-256.
fn pinned_manifest(chip: u32, store: &Store) -> Result<Vec<u8>> {
    let chip = format!("{chip:#x}");
    let chip = BORROWED_MANIFESTS.iter().find(|(c, _)| *c == chip).map_or(chip.as_str(), |(_, from)| from).to_owned();
    let (_, sha) = MANIFESTS
        .iter()
        .find(|(c, _)| *c == chip)
        .ok_or_else(|| Error::new(Code::NotFound, format!("no IM4M for chip {chip}")).hint("supply --im4m FILE"))?;
    let key = CacheKey::Sha256((*sha).to_owned());
    if let Some(bytes) = store.get(&key)? {
        return Ok(bytes);
    }
    let url = format!("{MANIFEST_BASE}/{chip}.im4m");
    let mut http = orchard_cache::http::Http::probe(&url, MANIFEST_TIMEOUT)?;
    use orchard_cache::source::Source;
    if http.size() > MAX_MANIFEST {
        return Err(Error::new(Code::Format, format!("{url} is larger than a manifest")));
    }
    let size = http.size() as usize;
    let bytes = http.read_at(0, size)?;
    // put checks the bytes against the pinned SHA-256.
    store.put(&key, &bytes).map_err(|e| e.context(url.clone()))?;
    Ok(bytes)
}

fn cached(store: &Store, key: &CacheKey) -> Result<Option<Images>> {
    let Some(index) = store.get(key)? else {
        return Ok(None);
    };
    let Ok(index) = serde_json::from_slice::<Index>(&index) else {
        return Ok(None);
    };
    let mut files = Vec::new();
    for (name, sha256) in index.files {
        match store.get(&CacheKey::Sha256(sha256))? {
            Some(bytes) => files.push((name, bytes)),
            None => return Ok(None),
        }
    }
    Ok(Some(files))
}

fn cache(store: &Store, key: &CacheKey, files: &[(String, Vec<u8>)]) -> Result<()> {
    let mut index = Index { files: Vec::new() };
    for (name, bytes) in files {
        let sha256 = store::sha256(bytes);
        store.put(&CacheKey::Sha256(sha256.clone()), bytes)?;
        index.files.push((name.clone(), sha256));
    }
    let index = serde_json::to_vec(&index).expect("an index serializes");
    store.put(key, &index)
}

#[derive(Clone)]
pub struct Plan {
    chain: String,
    recipe: Recipe,
    flow: Flow,
    stages: Vec<Stage>,
    /// The inputs iBoot loads as firmware, by input name, in the order they
    /// are sent: each is built into `firmware-NAME.img4`.
    loaded_by_iboot: Vec<String>,
    /// SHA-256 of a built image by file name, where one has been measured.
    outputs: BTreeMap<String, String>,
    public_keys: BTreeMap<String, crate::catalog::PublicKey>,
    /// The boot arguments a 32-bit iBoot is built with, in place of
    /// [`boot_args32`]'s ([`Plan::with_boot_args`]).
    boot_args: Option<String>,
}

/// Inputs retained across the device-key step; finishing never fetches again.
pub struct Prepared {
    plan: Plan,
    key: CacheKey,
    manifest: Option<Vec<u8>>,
    inputs: BTreeMap<String, Vec<u8>>,
    keys: Keys,
    missing: Vec<Missing>,
    cached: Option<Images>,
}

struct Missing {
    member: String,
    kind: &'static str,
    bag: [u8; 48],
    pinned: bool,
}

impl Prepared {
    pub fn needs_device(&self) -> bool {
        !self.missing.is_empty()
    }

    pub fn check_restore(&self, kernel: &[u8], stub: Option<&[u8]>) -> Result<()> {
        orchard_formats::kernelcache::restore(
            kernel,
            stub,
            self.manifest
                .as_deref()
                .ok_or_else(|| Error::new(Code::Format, "restore needs an IMG4 manifest"))?,
        )?;
        Ok(())
    }

    /// Stages the missing keys. `decrypt` turns each keybag into its IV and
    /// key on a device; the device side supplies it, so building firmware
    /// never opens USB.
    pub fn acquire(
        &mut self,
        decrypt: impl FnOnce(&[[u8; 48]]) -> Result<Vec<[u8; 48]>>,
    ) -> Result<()> {
        if self.missing.is_empty() {
            return Ok(());
        }
        self.check_acquisition()?;
        let bags: Vec<_> = self.missing.iter().map(|m| m.bag).collect();
        let replies = decrypt(&bags)?;
        for (missing, bytes) in self.missing.iter().zip(replies) {
            let key = Key {
                iv: bytes[..16].try_into().unwrap(),
                key: bytes[16..].to_vec(),
            };
            self.keys.stage(
                &self.plan.recipe.ipsw.sha256,
                &missing.member,
                missing.kind,
                &key,
            )?;
        }
        self.missing.clear();
        Ok(())
    }

    pub fn check_acquisition(&self) -> Result<()> {
        if self.missing.iter().any(|m| !m.pinned) {
            return Err(Error::new(
                Code::Format,
                "device key acquisition requires a SHA-256 for each encrypted input",
            ));
        }
        Ok(())
    }

    pub fn finish(mut self, store: &Store) -> Result<Images> {
        if let Some(files) = self.cached {
            return Ok(files);
        }
        if let Some(missing) = self.missing.first() {
            return Err(Error::new(Code::NotFound, "no firmware key").context(&missing.member)
                .hint("use fw build --device-keys with a compatible DFU device, or supply --keys FILE"));
        }
        let files = match &self.manifest {
            Some(manifest) => self
                .plan
                .build_img4(&self.inputs, &mut self.keys, manifest)?,
            None => self.plan.build_img3(&self.inputs, &mut self.keys)?,
        };
        self.plan.verify(&files)?;
        self.keys.commit()?;
        cache(store, &self.key, &files)?;
        Ok(files)
    }
}

/// How a chip's boot images are decoded, wrapped and laid out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// 64-bit IMG4: each stage wrapped with the manifest, plus DeviceTree,
    /// trust cache, the firmware iBoot loads and the manifest itself.
    Img4,
    /// 32-bit IMG3: a raw patched iBSS and a plain (and encrypted) iBEC.
    Img3,
}

/// One boot stage and the steps that patch its decoded image.
#[derive(Clone)]
struct Stage {
    name: String,
    steps: Vec<BootStep>,
}

impl Plan {
    pub fn new(catalog: &Catalog, board: &Board, chain: Option<&str>) -> Result<Self> {
        Self::of(catalog, board, chain, false)
    }

    /// The `iboot` chain of the firmware whose restore system the 32-bit
    /// ramdisk route starts: the newest one of the board's that names it
    /// (`RestoreRamDisk`, `RestoreKernelCache`). A board can have a newer
    /// firmware beside it, which its install starts from.
    pub fn restore(catalog: &Catalog, board: &Board) -> Result<Self> {
        Self::of(catalog, board, Some("iboot"), true)
    }

    fn of(catalog: &Catalog, board: &Board, chain: Option<&str>, restore: bool) -> Result<Self> {
        let data = board.boot_data()?;
        // The firmware a plain chain is made from: the newest, or the
        // newest with a restore system.
        let version = |f: &crate::catalog::Firmware| f.ipsw.version.split('.').map(|part| part.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
        let build = data
            .firmware
            .iter()
            .filter(|(_, f)| !restore || [RESTORE_RAMDISK, RESTORE_KERNEL].iter().all(|name| f.inputs.contains_key(*name)))
            .max_by_key(|(_, f)| version(f))
            .map(|(build, _)| build);
        if restore && build.is_none() {
            return Err(Error::new(Code::NotFound, format!("the board data names no {RESTORE_RAMDISK} for the {}", board.name)).hint("update: orchard data update"));
        }
        let chip = catalog.board_chip(board)?;
        // No chain named and none in the data (orchard's plain boot.json,
        // every board's now): the `iboot` chain, the one the ibss route
        // starts.
        let chain = chain.or_else(|| data.chains.is_empty().then_some("iboot"));
        // The `iboot` chain needs no recipe: the open patcher of the chip's
        // image format on every stage the chip loads, from the board's
        // firmware.
        // The A12's and A12X's iBoot is beyond the open patcher: there the anchor
        // patcher, and with it any manifest, since no chip manifest of ours
        // is this chip's.
        let patcher = match (chip.patcher.as_str(), chip.image_format.as_str()) {
            ("cascadia-anchor", "im4p") => Some("cascadia-anchor"),
            ("", "im4p") => Some("hbootpatcher"),
            ("", "img3") => Some("iboot32patcher"),
            _ => None,
        };
        let plain = match (chain, build, patcher) {
            (Some("iboot"), Some(build), Some(patcher)) if !data.chains.contains_key("iboot") => {
                let mut params = serde_json::Map::new();
                if patcher == "cascadia-anchor" {
                    // Experimental (ORCHARD_ANCHOR_BOOTARGS): other arguments, such
                    // as a ramdisk boot's, which this patch replaces as a whole.
                    params.insert("boot_args".into(), std::env::var("ORCHARD_ANCHOR_BOOTARGS").unwrap_or_else(|_| ANCHOR_BOOTARGS.into()).into());
                    params.insert("any_manifest".into(), true.into());
                }
                let step = crate::catalog::BootStep { name: patcher.into(), params };
                Some(crate::catalog::ChainRecipe {
                    firmware: build.clone(),
                    patch: chip
                        .stages
                        .iter()
                        .map(|stage| {
                            let mut steps = vec![step.clone()];
                            if stage == "iBEC" && TRUST_CACHE_MANIFESTS.iter().any(|(c, _)| *c == board.chip) {
                                steps.push(crate::catalog::BootStep { name: ANY_MANIFEST.into(), params: Default::default() });
                            }
                            (stage.clone(), steps)
                        })
                        .collect(),
                    outputs: Default::default(),
                    source: "the open patcher on each stage of the chip".into(),
                })
            }
            _ => None,
        };
        let (chain, recipe) = match (&plain, chain) {
            (Some(recipe), _) => ("iboot", recipe),
            (None, Some(name)) => data.chain(name)?,
            (None, None) => data.sole_chain()?,
        };
        let firmware = data.recipe(recipe)?;

        let flow = match chip.image_format.as_str() {
            "im4p" => Flow::Img4,
            "img3" => Flow::Img3,
            other => {
                return Err(Error::new(
                    Code::Unsupported,
                    format!("chip image format {other:?} has no boot builder"),
                )
                .context(&chip.name))
            }
        };
        let chip_stages = chip.stages;
        if chip_stages != ["iBSS"] && chip_stages != ["iBSS", "iBEC"] {
            return Err(
                Error::new(Code::Format, "expected iBSS or iBSS/iBEC boot stages")
                    .context(&chip.name),
            );
        }
        if flow == Flow::Img3 && chip_stages != ["iBSS", "iBEC"] {
            return Err(Error::new(
                Code::Format,
                format!("the {chain} chain needs iBSS and iBEC stages"),
            ));
        }
        // A recipe may only patch stages the chip actually loads.
        for stage in recipe.patch.keys() {
            if !chip_stages.iter().any(|s| s == stage) {
                return Err(Error::new(
                    Code::Format,
                    format!("the {chain} recipe patches {stage}, which this chip does not load"),
                ));
            }
        }
        let stages: Vec<Stage> = chip_stages
            .iter()
            .map(|name| Stage {
                name: name.clone(),
                steps: recipe.patch.get(name).cloned().unwrap_or_default(),
            })
            .collect();
        // Report an unknown or unimplemented step before any firmware is fetched.
        for stage in &stages {
            for step in &stage.steps {
                known_step(&step.name)?;
                if step.name == "cascadia-anchor" {
                    anchor_args(&step.params)?;
                    if flow != Flow::Img4 || stage.name != "iBSS" {
                        return Err(Error::new(
                            Code::Unsupported,
                            "cascadia-anchor patches an ARM64 iBSS only",
                        ));
                    }
                }
            }
        }

        for name in &chip_stages {
            member(&firmware, name)?;
        }
        if flow == Flow::Img4 {
            member(&firmware, "DeviceTree")?;
        }
        let loaded_by_iboot = data.firmware[&recipe.firmware].loaded_by_iboot.clone();
        for (i, name) in loaded_by_iboot.iter().enumerate() {
            loaded_input(&firmware, &chip_stages, name)?;
            if loaded_by_iboot[..i].contains(name) {
                return Err(
                    Error::new(Code::Format, "iBoot loads the same firmware twice").context(name),
                );
            }
        }
        if flow == Flow::Img3 && !loaded_by_iboot.is_empty() {
            return Err(Error::new(
                Code::Unsupported,
                format!("the {chain} chain is IMG3, whose iBoot is given no firmware to load"),
            ));
        }
        Ok(Self {
            chain: chain.to_owned(),
            recipe: firmware,
            flow,
            stages,
            loaded_by_iboot,
            outputs: recipe.outputs.clone(),
            public_keys: data.firmware[&recipe.firmware].keys.clone(),
            boot_args: None,
        })
    }

    /// The chain this plan builds.
    /// The exact Apple firmware selected for this boot plan.
    pub fn firmware(&self) -> &crate::catalog::Ipsw {
        &self.recipe.ipsw
    }

    /// One of the firmware's files as Apple ships it, by its name in the
    /// board's boot data, such as `DeviceTree`.
    pub fn input(&self, board: &Board, store: &Store, name: &str) -> Result<Vec<u8>> {
        Ok(Inputs::new(store, board, &self.recipe).get(name, MAX_IMAGE)?.bytes)
    }

    /// Apple's device tree for a 32-bit iBEC, as plaintext IMG3 where its
    /// key is known (the key file, else the board data's public keys): an
    /// iBEC started from kDFU takes nothing encrypted, since iOS has turned
    /// the device's key off (Project Cascadia sent it decrypted from pwned
    /// DFU too, `devices/a5/docs/research/boot-strategy.md`). Without a key
    /// it comes as the firmware has it, encrypted, with `false`: only an
    /// iBEC that a boot ROM entered by checkm8 still decrypts it.
    pub fn img3_devicetree(&self, board: &Board, store: &Store, keys: Option<&std::path::Path>) -> Result<(Vec<u8>, bool)> {
        let bytes = self.input(board, store, "DeviceTree")?;
        match self.img3_payload(&bytes, "DeviceTree", keys, store)? {
            Some(tree) => Ok((img3::Image::parse(&bytes).context("DeviceTree")?.plain(&tree).context("DeviceTree")?, true)),
            None => Ok((bytes, false)),
        }
    }

    /// What the IMG3 file `bytes` (the input `name`) carries, decrypted
    /// where it is encrypted: with the key file's key, else the board
    /// data's public one. None where it is encrypted and no key is known.
    fn img3_payload(&self, bytes: &[u8], name: &str, keys: Option<&std::path::Path>, store: &Store) -> Result<Option<Vec<u8>>> {
        let image = img3::Image::parse(bytes).context(name.to_owned())?;
        if !image.encrypted {
            return Ok(Some(image.decode(None).context(name.to_owned())?));
        }
        let member = member(&self.recipe, name)?;
        let key = match Keys::new(keys, store.dir()).lookup(&self.recipe.ipsw.sha256, member, "img3")? {
            Some(key) => key,
            None => match self.public_keys.get(member) {
                Some(public) => public.decode("img3")?,
                None => return Ok(None),
            },
        };
        Ok(Some(image.decode(Some(&key)).context(name.to_owned())?))
    }

    /// Fetches what [`Plan::img3_restore`] reads, where the board data names
    /// it: nothing is decrypted or built.
    pub fn fetch_restore32(&self, board: &Board, store: &Store) -> Result<()> {
        for (name, most) in [("RestoreRamDisk", MAX_RAMDISK), ("DeviceTree", MAX_IMAGE), ("RestoreKernelCache", MAX_IMAGE)] {
            if self.recipe.inputs.contains_key(name) {
                Inputs::new(store, board, &self.recipe).get(name, most)?;
            }
        }
        Ok(())
    }

    /// Apple's restore system of the board's firmware for a 32-bit iBEC:
    /// the restore ramdisk, the device tree and the restore kernel, each an
    /// IMG3 file that is not encrypted (an iBEC takes nothing else where
    /// iOS has turned the device's key off, and the ramdisk is changed).
    /// `program` takes the place of [`RESTORED`] in the ramdisk, the
    /// program launchd starts there, in that file's own blocks; `token` is
    /// written after it, where the program reads it.
    ///
    /// The board data names the two files (`RestoreRamDisk`,
    /// `RestoreKernelCache`) and gives their public keys.
    pub fn img3_restore(&self, board: &Board, store: &Store, keys: Option<&std::path::Path>, program: &[u8], token: &str) -> Result<Restore32> {
        let plain = |name: &str, most: u64| -> Result<(Vec<u8>, Vec<u8>)> {
            if !self.recipe.inputs.contains_key(name) {
                return Err(Error::new(Code::NotFound, format!("the board data names no {name} for the {}", board.name)).hint("update: orchard data update"));
            }
            let bytes = Inputs::new(store, board, &self.recipe).get(name, most)?.bytes;
            match self.img3_payload(&bytes, name, keys, store)? {
                Some(payload) => Ok((bytes, payload)),
                None => Err(Error::new(Code::NotFound, format!("the board data has no key for the {name} of the {}", board.name))),
            }
        };
        let wrap = |name: &str, (bytes, payload): (Vec<u8>, Vec<u8>)| -> Result<Vec<u8>> { Ok(img3::Image::parse(&bytes).context(name.to_owned())?.plain(&payload).context(name.to_owned())?) };
        let (ramdisk, mut disk) = plain("RestoreRamDisk", MAX_RAMDISK)?;
        let with_token = [program, b"ORCHARD-TOKEN=", token.as_bytes()].concat();
        orchard_formats::hfs_edit::replace(&mut disk, RESTORED, &with_token).map_err(|refusal| match refusal {
            orchard_formats::hfs_edit::Refusal::Format(e) => Error::from(e).context(RESTORED).context("the restore ramdisk"),
            orchard_formats::hfs_edit::Refusal::TooLarge { needs, has, free } => {
                Error::new(Code::TooLarge, format!("the program takes {needs} bytes in the restore ramdisk; the file it replaces has {has}, and the ramdisk {free} free"))
            }
        })?;
        let back = orchard_formats::hfs::Volume::open(&disk[..], 0).and_then(|mut volume| volume.read(RESTORED)).map_err(Error::from).context(RESTORED)?;
        if back != with_token {
            return Err(Error::new(Code::Format, "does not read back as the program").context(RESTORED));
        }
        Ok(Restore32 {
            ramdisk: wrap("RestoreRamDisk", (ramdisk, disk))?,
            devicetree: wrap("DeviceTree", plain("DeviceTree", MAX_IMAGE)?)?,
            kernel: wrap("RestoreKernelCache", plain("RestoreKernelCache", MAX_IMAGE)?)?,
        })
    }

    /// The same plan for a 32-bit iBoot that gives its kernel `args`, such
    /// as Apple's restore kernel the ramdisk's (`rd=md0`). The built files
    /// are kept apart from those with other arguments.
    pub fn with_boot_args(mut self, args: &str) -> Self {
        self.boot_args = Some(args.to_owned());
        self
    }

    fn boot_args32(&self) -> String {
        self.boot_args.clone().unwrap_or_else(boot_args32)
    }

    pub fn chain(&self) -> &str {
        &self.chain
    }

    /// Builds the chain's files and writes them into `out`.
    pub fn build(
        &self,
        board: &Board,
        store: &Store,
        boot: &Boot<'_>,
        out: &std::path::Path,
    ) -> Result<Vec<Written>> {
        self.images(board, store, boot)?
            .iter()
            .map(|(name, bytes)| firmware_build::write(out, name, bytes))
            .collect()
    }

    /// The chain's files, in memory: from the cache when this recipe has
    /// been built before, else built now and cached. Either way they are
    /// checked against the hashes the recipe records.
    pub fn images(&self, board: &Board, store: &Store, boot: &Boot<'_>) -> Result<Images> {
        self.prepare(board, store, boot)?.finish(store)
    }

    /// The firmware's files [`Plan::prepare`] reads, by input name, in its
    /// order: the chip's stages, and for IMG4 the device tree and what
    /// iBoot loads as firmware.
    fn input_names(&self) -> Vec<&str> {
        let mut names: Vec<_> = self.stages.iter().map(|s| s.name.as_str()).collect();
        if self.flow == Flow::Img4 {
            names.push("DeviceTree");
            names.extend(self.loaded_by_iboot.iter().map(String::as_str));
        }
        names
    }

    /// Fetches what [`Plan::prepare`] reads over the network, and nothing
    /// else: the IM4M manifest (`im4m`: the one given, as in [`Boot`]) and,
    /// where the chain isn't in the cache as built, Apple's files for it.
    /// They are kept in the store, where a `prepare` after it finds them.
    /// Nothing is decoded, patched, built or asked of a device here: a
    /// start is fetched ahead with it and does what it did.
    /// `go`: whether it is still needed; a fetch another choice replaced
    /// ends within a moment (`orchard_cache::http::stopped` knows its
    /// error), and the files that were whole by then stay in the store.
    pub fn fetch(&self, board: &Board, store: &Store, im4m: Option<&std::path::Path>, go: &orchard_cache::http::Go) -> Result<()> {
        orchard_cache::http::while_needed(go.clone(), || self.fetch_all(board, store, im4m))
    }

    fn fetch_all(&self, board: &Board, store: &Store, im4m: Option<&std::path::Path>) -> Result<()> {
        let manifest = match self.flow {
            Flow::Img4 => Some(self.manifest(board, im4m, store)?),
            Flow::Img3 => None,
        };
        if cached(store, &CacheKey::Origin(self.made_from(manifest.as_deref())))?.is_some() {
            return Ok(());
        }
        let mut source = Inputs::new(store, board, &self.recipe);
        for name in self.input_names() {
            source.get(name, MAX_IMAGE)?;
        }
        Ok(())
    }

    pub fn prepare(&self, board: &Board, store: &Store, boot: &Boot<'_>) -> Result<Prepared> {
        let manifest = match self.flow {
            Flow::Img4 => {
                let manifest = self.manifest(board, boot.im4m, store)?;
                img4::manifest(&manifest)?;
                Some(manifest)
            }
            Flow::Img3 if boot.im4m.is_some() => {
                return Err(Error::new(
                    Code::InvalidInput,
                    "this chain uses IMG3, which takes no IM4M manifest",
                ));
            }
            Flow::Img3 => None,
        };
        let key = CacheKey::Origin(self.made_from(manifest.as_deref()));
        let cached = cached(store, &key)?;
        if let Some(files) = &cached {
            self.verify(files)?;
        }
        let mut prepared = Prepared {
            plan: self.clone(),
            key,
            manifest,
            inputs: BTreeMap::new(),
            keys: Keys::new(boot.keys, store.dir()),
            missing: Vec::new(),
            cached,
        };
        if prepared.cached.is_some() {
            return Ok(prepared);
        }
        let mut source = Inputs::new(store, board, &self.recipe);
        for name in self.input_names() {
            let bytes = source.get(name, MAX_IMAGE)?.bytes;
            let (encrypted, kind) = match self.flow {
                Flow::Img3 => (img3::Image::parse(&bytes)?.encrypted, "img3"),
                Flow::Img4 => (img4::encrypted(&bytes)?, "im4p"),
            };
            if encrypted {
                let member = member(&self.recipe, name)?;
                if prepared
                    .keys
                    .lookup(&self.recipe.ipsw.sha256, member, kind)?
                    .is_none()
                {
                    if let Some(public) = self.public_keys.get(member) {
                        prepared.keys.stage(
                            &self.recipe.ipsw.sha256,
                            member,
                            kind,
                            &public.decode(kind)?,
                        )?;
                    } else {
                        let bag = match (self.flow, name) {
                            (Flow::Img3, "iBSS") => img3::Image::parse(&bytes)?.keybag(b"ssbi")?,
                            (Flow::Img3, "iBEC") => img3::Image::parse(&bytes)?.keybag(b"cebi")?,
                            (Flow::Img4, name) => orchard_formats::im4p::keybag(
                                &bytes,
                                &match name {
                                    "iBSS" => *b"ibss",
                                    "iBEC" => *b"ibec",
                                    "DeviceTree" => *b"dtre",
                                    // Firmware iBoot loads: its own type.
                                    _ => orchard_formats::im4p::kind(&bytes).context(name)?,
                                },
                            )?,
                            _ => unreachable!(),
                        };
                        prepared.missing.push(Missing {
                            member: member.to_owned(),
                            kind,
                            bag,
                            pinned: self.recipe.inputs[name].sha256.is_some(),
                        });
                    }
                }
            }
            prepared.inputs.insert(name.to_owned(), bytes);
        }
        Ok(prepared)
    }

    /// Everything the built files depend on, as the text they are cached
    /// under: the build code's number, the firmware and the place of each
    /// input in it,
    /// each stage's patch steps with the bundled patcher they run, and what
    /// the image format adds (the manifest, trust cache and the firmware
    /// iBoot loads, or the boot arguments).
    fn made_from(&self, manifest: Option<&[u8]>) -> String {
        let mut lines = vec![
            format!("boot firmware, build code {BUILD}"),
            format!("chain {}, ipsw {}", self.chain, self.recipe.ipsw.sha256),
        ];
        let input = |name: &str| match self.recipe.inputs.get(name) {
            Some(input) => input.location.to_string(),
            None => String::new(),
        };
        for stage in &self.stages {
            lines.push(format!("stage {}, {}", stage.name, input(&stage.name)));
            for step in &stage.steps {
                let params = serde_json::Value::Object(step.params.clone());
                let tool = match step.name.as_str() {
                    "hbootpatcher" => format!("{}, reset check 1", Patcher::Arm64.sha256()),
                    "iboot32patcher" => Patcher::Arm32.sha256(),
                    _ => String::new(),
                };
                lines.push(format!("step {} {params} {tool}", step.name));
            }
        }
        match manifest {
            Some(manifest) => {
                lines.push(format!("device tree, {}", input("DeviceTree")));
                lines.push(format!("manifest {}", store::sha256(manifest)));
                lines.push(format!("trust cache {}", store::sha256(TRUST_CACHE)));
                for name in &self.loaded_by_iboot {
                    lines.push(format!("loaded by iBoot {name}, {}", input(name)));
                }
            }
            None => lines.push(format!("boot arguments {}", self.boot_args32())),
        }
        lines.join("\n")
    }

    /// The IM4M manifest to sign with: the one given, or the pinned one for
    /// the board's chip (from the cache, else downloaded and checked).
    fn manifest(&self, board: &Board, given: Option<&std::path::Path>, store: &Store) -> Result<Vec<u8>> {
        match given {
            Some(path) => firmware_build::read_capped(
                File::open(path).context(path.display())?,
                MAX_MANIFEST,
                path,
            ),
            None => pinned_manifest(board.chip, store),
        }
    }

    fn build_img4(
        &self,
        inputs: &BTreeMap<String, Vec<u8>>,
        keys: &mut Keys,
        manifest: &[u8],
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let mut files = Vec::new();
        for stage in &self.stages {
            let bytes = self.decode_im4p(inputs, keys, &stage.name)?;
            let patched = apply_steps(&bytes, &stage.steps, "").context(&stage.name)?;
            let (name, kind) = if stage.name == "iBSS" {
                ("ibss.img4", b"ibss")
            } else {
                ("ibec.img4", b"ibec")
            };
            files.push((name.into(), img4::wrap(kind, &patched, manifest)?));
            if stage.name == "iBSS" {
                files.push(("ibss.raw".into(), patched));
            }
        }
        let tree = self.decode_im4p(inputs, keys, "DeviceTree")?;
        files.push((
            "devicetree.img4".into(),
            img4::wrap(b"rdtr", &tree, manifest)?,
        ));
        files.push((
            "trustcache.img4".into(),
            img4::wrap(b"rtsc", TRUST_CACHE, manifest)?,
        ));
        // Firmware iBoot loads, wrapped as the IPSW's own container is typed
        // (`siof` for SmartIO's, Apple's SIO component).
        for name in &self.loaded_by_iboot {
            let kind = orchard_formats::im4p::kind(&inputs[name]).context(name)?;
            let payload = self.decode_im4p(inputs, keys, name)?;
            files.push((loaded_file(name), img4::wrap(&kind, &payload, manifest)?));
        }
        files.push(("im4m.der".into(), manifest.to_vec()));
        Ok(files)
    }

    fn decode_im4p(
        &self,
        inputs: &BTreeMap<String, Vec<u8>>,
        keys: &mut Keys,
        name: &str,
    ) -> Result<Vec<u8>> {
        let bytes = &inputs[name];
        let key = if img4::encrypted(bytes).context(name)? {
            Some(self.key(keys, name, "im4p")?)
        } else {
            None
        };
        img4::decode(bytes, key.as_ref(), MAX_IMAGE as usize).context(name)
    }

    fn build_img3(
        &self,
        inputs: &BTreeMap<String, Vec<u8>>,
        keys: &mut Keys,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let ibss_steps = self.steps("iBSS");
        let ibss = &inputs["iBSS"];
        let image = img3::Image::parse(ibss).context("iBSS")?;
        let key = self.img3_key(keys, &image, "iBSS")?;
        let ibss =
            apply_steps(&image.decode(key.as_ref())?, ibss_steps, &self.boot_args32()).context("iBSS")?;

        let ibec_steps = self.steps("iBEC");
        let ibec = &inputs["iBEC"];
        let image = img3::Image::parse(ibec).context("iBEC")?;
        let key = self.img3_key(keys, &image, "iBEC")?;
        let patched =
            apply_steps(&image.decode(key.as_ref())?, ibec_steps, &self.boot_args32()).context("iBEC")?;

        let mut files = vec![
            ("ibss.raw".into(), ibss),
            ("ibec.plain.img3".into(), image.plain(&patched)?),
        ];
        if let Some(key) = key {
            files.push(("ibec.encrypted.img3".into(), image.encrypt(&patched, &key)?));
        }
        Ok(files)
    }

    /// The patch steps for a stage, or none if the recipe patches it none.
    fn steps(&self, name: &str) -> &[BootStep] {
        self.stages
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.steps.as_slice())
            .unwrap_or_default()
    }

    /// The key for an encrypted IMG3 stage, from the key file.
    fn img3_key(&self, keys: &mut Keys, image: &img3::Image, name: &str) -> Result<Option<Key>> {
        if image.encrypted {
            Ok(Some(self.key(keys, name, "img3")?))
        } else {
            Ok(None)
        }
    }

    fn key(&self, keys: &mut Keys, name: &str, kind: &str) -> Result<Key> {
        keys.get(&self.recipe.ipsw.sha256, member(&self.recipe, name)?, kind)
    }

    /// Fails if a built file does not match the recipe's recorded hash. A file
    /// with no recorded hash is not checked.
    fn verify(&self, files: &[(String, Vec<u8>)]) -> Result<()> {
        for (name, bytes) in files {
            if let Some(want) = self.outputs.get(name) {
                let got = store::sha256(bytes);
                if &got != want {
                    return Err(Error::new(
                        Code::Format,
                        format!("built {name} does not match the recorded hash"),
                    )
                    .hint("the firmware or the patch data may have changed"));
                }
            }
        }
        Ok(())
    }
}

/// Applies a stage's steps in order to its decoded image.
fn apply_steps(bytes: &[u8], steps: &[BootStep], bootargs: &str) -> Result<Vec<u8>> {
    let mut data = bytes.to_vec();
    for step in steps {
        data = apply_step(&step.name, &step.params, &data, bootargs).context(&step.name)?;
    }
    Ok(data)
}

fn apply_step(
    name: &str,
    params: &serde_json::Map<String, serde_json::Value>,
    data: &[u8],
    bootargs: &str,
) -> Result<Vec<u8>> {
    match name {
        "hbootpatcher" => Ok(iboot::reset_check::patch(&Patcher::Arm64.patch(data, "")?)?),
        ANY_MANIFEST => Ok(iboot::manifest_lock::patch(data)?),
        "iboot32patcher" => Patcher::Arm32.patch(data, bootargs),
        "bytes" => bytes_patch(params, data),
        "cascadia-anchor" => {
            let patched = iboot::anchor::patch(data, anchor_args(params)?)?;
            Ok(if any_manifest(params) { iboot::anchor::any_manifest(&patched)? } else { patched })
        }
        _ => Err(unsupported_step(name)),
    }
}

/// The steps this version can run; others are reported before any work starts.
fn known_step(name: &str) -> Result<()> {
    match name {
        "hbootpatcher" | ANY_MANIFEST | "iboot32patcher" | "bytes" | "cascadia-anchor" => Ok(()),
        _ => Err(unsupported_step(name)),
    }
}

fn unsupported_step(name: &str) -> Error {
    Error::new(Code::Unsupported, format!("{name}: unknown patch step"))
}

/// Whether the step also lets the iBSS take any manifest.
fn any_manifest(params: &serde_json::Map<String, serde_json::Value>) -> bool {
    params.get("any_manifest").and_then(|value| value.as_bool()) == Some(true)
}

fn anchor_args(params: &serde_json::Map<String, serde_json::Value>) -> Result<&str> {
    let known = 1 + usize::from(params.get("any_manifest").is_some_and(|value| value.is_boolean()));
    let args = params
        .get("boot_args")
        .and_then(|value| value.as_str())
        .filter(|_| params.len() == known)
        .ok_or_else(|| {
            Error::new(
                Code::Format,
                "cascadia-anchor expects a boot_args string and at most any_manifest",
            )
        })?;
    iboot::anchor::validate_args(args)?;
    Ok(args)
}

/// Replaces `original` with `replacement` at `offset` in the decoded image,
/// after checking the original bytes are there.
fn bytes_patch(
    params: &serde_json::Map<String, serde_json::Value>,
    data: &[u8],
) -> Result<Vec<u8>> {
    let str = |key: &str| {
        params
            .get(key)
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::new(Code::Format, format!("bytes step needs a {key}")))
    };
    let s = str("offset")?;
    let offset = usize::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16)
        .map_err(|_| Error::new(Code::Format, "bytes offset is not a hex number"))?;
    let original = crypto::hex(str("original")?)?;
    let replacement = crypto::hex(str("replacement")?)?;
    if original.len() != replacement.len() {
        return Err(Error::new(
            Code::Format,
            "bytes original and replacement are different lengths",
        ));
    }
    let end = offset
        .checked_add(original.len())
        .filter(|&end| end <= data.len())
        .ok_or_else(|| Error::new(Code::Format, "bytes offset is past the end of the image"))?;
    let mut out = data.to_vec();
    if out[offset..end] != original[..] {
        return Err(Error::new(
            Code::Format,
            "bytes original does not match the image at that offset",
        )
        .hint("the image may be from a different build than the data expects"));
    }
    out[offset..end].copy_from_slice(&replacement);
    Ok(out)
}

/// The built file of an input iBoot loads as firmware.
pub fn loaded_file(name: &str) -> String {
    format!("{LOADED_PREFIX}{name}.img4")
}

/// The input an iBoot-loaded firmware file was built from, by its file name.
pub fn loaded_name(file: &str) -> Option<&str> {
    file.strip_prefix(LOADED_PREFIX)?.strip_suffix(".img4")
}

const LOADED_PREFIX: &str = "firmware-";

/// Checks an input iBoot loads as firmware: an archive member, not one of the
/// boot images, with a name that makes a plain file name.
fn loaded_input(recipe: &Recipe, stages: &[String], name: &str) -> Result<()> {
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !plain || stages.iter().any(|s| s == name) || name == "DeviceTree" {
        return Err(
            Error::new(Code::Format, "not an input iBoot can load as firmware").context(name),
        );
    }
    member(recipe, name)?;
    Ok(())
}

fn member<'a>(recipe: &'a Recipe, name: &str) -> Result<&'a str> {
    match recipe.inputs.get(name).map(|i| &i.location) {
        Some(Location::Member(path)) | Some(Location::MemberOf { member: path, .. }) => Ok(path),
        _ => Err(Error::new(Code::Format, "boot input needs an archive member").context(name)),
    }
}

#[cfg(test)]
mod tests {
    /// The pinned manifest table: one entry per chip, real SHA-256 hashes.
    #[test]
    fn the_manifest_pins_are_well_formed() {
        let mut chips: Vec<_> = MANIFESTS.iter().map(|(c, _)| *c).collect();
        chips.dedup();
        assert_eq!(chips.len(), MANIFESTS.len());
        assert!(MANIFESTS.iter().all(|(c, s)| c.starts_with("0x") && s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())));
    }

    /// The A7's trust cache goes with the A8's manifest; every other chip's
    /// with its own.
    #[test]
    fn only_the_a7_borrows_a_manifest_for_the_trust_cache() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path())).unwrap();
        for (chip, _) in MANIFESTS {
            let chip = u32::from_str_radix(&chip[2..], 16).unwrap();
            if chip != 0x8960 {
                assert_eq!(trust_cache_manifest(chip, &store).unwrap(), None);
            }
        }
        assert_eq!(TRUST_CACHE_MANIFESTS, [(0x8960, 0x7000)]);
        assert!(known_step(ANY_MANIFEST).is_ok());
    }

    /// Every pinned manifest downloads and matches its hash (network; run with
    /// `cargo test -p orchard-boards -- --ignored manifests_download`).
    #[test]
    #[ignore]
    fn manifests_download() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path())).unwrap();
        for (chip, _) in MANIFESTS {
            let chip = u32::from_str_radix(&chip[2..], 16).unwrap();
            let bytes = pinned_manifest(chip, &store).unwrap();
            img4::manifest(&bytes).unwrap();
            // The second time it comes from the cache.
            assert_eq!(pinned_manifest(chip, &store).unwrap(), bytes);
        }
    }

    use super::*;
    use std::fs;

    const FW: &str = r#""12H321":{"version":"8.4.1","url":"https://e/x.ipsw","bytes":1,"sha256":"00","inputs":{
        "iBSS":{"ipsw":{"zip":"Firmware/dfu/iBSS"}},
        "iBEC":{"ipsw":{"zip":"Firmware/dfu/iBEC"}},
        "RestoreRamDisk":{"ipsw":{"zip":"ramdisk.dmg"}},
        "RestoreKernelCache":{"ipsw":{"zip":"kernelcache"}},
        "DeviceTree":{"ipsw":{"zip":"Firmware/DeviceTree"}}}}"#;

    /// A data directory with one chip and a board whose `boot.json` offers an
    /// `iboot` chain (hBootPatcher) and an `iboot32` chain (iBoot32Patcher on
    /// both stages).
    fn catalog(stages: &str, image_format: &str) -> (tempfile::TempDir, Catalog, Board) {
        let dir = tempfile::tempdir().unwrap();
        let chips = dir.path().join("chips");
        fs::create_dir_all(&chips).unwrap();
        fs::write(
            chips.join("c.toml"),
            format!(
                "cpid = 0x8010\nname = \"A10\"\nsoc = \"t8010\"\nstages = {stages}\nimage_format = \"{image_format}\"\n"
            ),
        )
        .unwrap();
        let board = dir.path().join("devices/x");
        fs::create_dir_all(&board).unwrap();
        fs::write(
            board.join("device.toml"),
            "[device]\nname = \"X\"\n[match.dfu]\nchip = 0x8010\nboard = 0x18\n",
        )
        .unwrap();
        fs::write(
            board.join("boot.json"),
            format!(
                r#"{{"schema":2,"device":"Test1,1","firmware":{{{FW}}},"chains":{{
                    "iboot":[{{"firmware":"12H321","patch":{{"iBSS":[{{"step":"hbootpatcher"}}]}},"source":"s"}}],
                    "iboot32":[{{"firmware":"12H321","patch":{{
                        "iBSS":[{{"step":"iboot32patcher"}}],
                        "iBEC":[{{"step":"iboot32patcher"}}]}},"source":"s"}}]}}}}"#
            ),
        )
        .unwrap();
        let catalog = Catalog::open(dir.path()).unwrap();
        let board = catalog.board("x").unwrap();
        (dir, catalog, board)
    }

    /// A board with two firmwares and no chains of its own: the install's
    /// iBoot is the newest one's, the ramdisk route's the newest one's that
    /// names Apple's restore system.
    #[test]
    fn the_restore_system_is_the_newest_firmwares_that_names_it() {
        let (dir, _, _) = catalog(r#"["iBSS", "iBEC"]"#, "img3");
        let one = |build: &str, version: &str, restore: bool| {
            let restore = if restore { r#","RestoreRamDisk":{"ipsw":{"zip":"r.dmg"}},"RestoreKernelCache":{"ipsw":{"zip":"k"}}"# } else { "" };
            format!(r#""{build}":{{"version":"{version}","url":"https://e/{build}.ipsw","bytes":1,"sha256":"00","inputs":{{"iBSS":{{"ipsw":{{"zip":"s"}}}},"iBEC":{{"ipsw":{{"zip":"e"}}}}{restore}}}}}"#)
        };
        let write = |firmware: String| {
            fs::write(dir.path().join("devices/x/boot.json"), format!(r#"{{"schema":2,"device":"Test1,1","firmware":{{{firmware}}}}}"#)).unwrap();
            let catalog = Catalog::open(dir.path()).unwrap();
            let board = catalog.board("x").unwrap();
            (catalog, board)
        };
        let (catalog, board) = write([one("14G60", "10.3.3", false), one("9B206", "5.1.1", true), one("12H321", "8.4.1", true)].join(","));
        assert_eq!(Plan::new(&catalog, &board, Some("iboot")).unwrap().firmware().build, "14G60");
        assert_eq!(Plan::restore(&catalog, &board).unwrap().firmware().build, "12H321");
        let (catalog, board) = write(one("14G60", "10.3.3", false));
        let e = Plan::restore(&catalog, &board).map(|_| ()).unwrap_err();
        assert_eq!(e.message, "the board data names no RestoreRamDisk for the x");
    }

    fn plan(stages: &str, image_format: &str, chain: &str) -> Result<()> {
        let (_dir, catalog, board) = catalog(stages, image_format);
        Plan::new(&catalog, &board, Some(chain)).map(|_| ())
    }

    /// Generated encrypted containers, cached by input hash; no network or real firmware.
    fn encrypted_inputs(plan: &mut Plan, store: &Store) -> Key {
        use orchard_formats::der::{write, IA5_STRING, INTEGER, OCTET_STRING, SEQUENCE};
        let key = Key {
            iv: [9; 16],
            key: vec![7; 32],
        };
        for stage in &mut plan.stages {
            stage.steps.clear();
        }
        let mut names: Vec<_> = plan.stages.iter().map(|s| s.name.clone()).collect();
        if plan.flow == Flow::Img4 {
            names.push("DeviceTree".into());
        }
        for name in names {
            let mut payload = vec![b'a'; 16];
            key.encrypt(&mut payload).unwrap();
            let bytes = if plan.flow == Flow::Img4 {
                let kind: &[u8] = match name.as_str() {
                    "iBSS" => b"ibss",
                    "iBEC" => b"ibec",
                    _ => b"dtre",
                };
                let bag = write(
                    SEQUENCE,
                    &[
                        write(INTEGER, &[1]),
                        write(OCTET_STRING, &[1; 16]),
                        write(OCTET_STRING, &[2; 32]),
                    ]
                    .concat(),
                );
                write(
                    SEQUENCE,
                    &[
                        write(IA5_STRING, b"IM4P"),
                        write(IA5_STRING, kind),
                        write(IA5_STRING, b""),
                        write(OCTET_STRING, &payload),
                        write(OCTET_STRING, &write(SEQUENCE, &bag)),
                    ]
                    .concat(),
                )
            } else {
                let mut body = b"GABK".to_vec();
                body.extend(68u32.to_le_bytes());
                body.extend(56u32.to_le_bytes());
                body.extend(1u32.to_le_bytes());
                body.extend(256u32.to_le_bytes());
                body.extend([2; 48]);
                body.extend(b"ATAD");
                body.extend(28u32.to_le_bytes());
                body.extend(16u32.to_le_bytes());
                body.extend(payload);
                let mut image = b"3gmI".to_vec();
                image.extend((20 + body.len() as u32).to_le_bytes());
                image.extend((body.len() as u32).to_le_bytes());
                image.extend([0; 4]);
                image.extend(if name == "iBSS" { b"ssbi" } else { b"cebi" });
                image.extend(body);
                image
            };
            let hash = store::sha256(&bytes);
            plan.recipe.inputs.get_mut(&name).unwrap().sha256 = Some(hash.clone());
            store.put(&CacheKey::Sha256(hash), &bytes).unwrap();
        }
        plan.outputs
            .insert("ibss.raw".into(), store::sha256(&[b'a'; 16]));
        key
    }

    #[test]
    fn encrypted_builds_use_public_defaults_then_automatic_cache() {
        for (format, stages, chain) in [
            ("img3", r#"["iBSS","iBEC"]"#, "iboot32"),
            ("im4p", r#"["iBSS","iBEC"]"#, "iboot"),
        ] {
            let (dir, catalog, board) = catalog(stages, format);
            let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
            let mut plan = Plan::new(&catalog, &board, Some(chain)).unwrap();
            let key = encrypted_inputs(&mut plan, &store);
            // A local manifest: a unit test never downloads the pinned one.
            let manifest = im4m(dir.path(), b"test");
            let boot = Boot {
                im4m: (format == "im4p").then_some(manifest.as_path()),
                ..Boot::default()
            };
            let encode =
                |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
            for input in plan.recipe.inputs.values() {
                if let Location::Member(member) = &input.location {
                    plan.public_keys.insert(
                        member.clone(),
                        crate::catalog::PublicKey {
                            kind: format.into(),
                            key: encode(&key.key),
                            iv: encode(&key.iv),
                            source: "generated test".into(),
                        },
                    );
                }
            }
            let files = plan.images(&board, &store, &boot).unwrap();
            assert!(store.dir().join("firmware-keys").is_dir());
            plan.public_keys.clear();
            // Changing only cache identity forces a real rebuild with cached keys.
            plan.chain.push_str("-again");
            assert_eq!(plan.images(&board, &store, &boot).unwrap(), files);
        }
    }

    #[test]
    fn acquired_keys_are_not_persisted_after_failed_verification() {
        let (dir, catalog, board) = catalog(r#"["iBSS"]"#, "im4p");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let mut plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        let key = encrypted_inputs(&mut plan, &store);
        let manifest = im4m(dir.path(), b"test");
        let boot = Boot { im4m: Some(&manifest), ..Boot::default() };
        let mut pending = plan.prepare(&board, &store, &boot).unwrap();
        assert!(pending.needs_device());
        for missing in &pending.missing {
            pending
                .keys
                .stage(
                    &plan.recipe.ipsw.sha256,
                    &missing.member,
                    missing.kind,
                    &key,
                )
                .unwrap();
        }
        pending.missing.clear();
        pending
            .plan
            .outputs
            .insert("ibss.raw".into(), store::sha256(b"wrong"));
        assert!(pending.finish(&store).is_err());
        assert!(!store.dir().join("firmware-keys").exists());
    }

    /// What is fetched ahead is what `prepare` reads: the same names, from
    /// the store without the network once they are there.
    #[test]
    fn a_fetch_ahead_reads_what_prepare_reads() {
        let (dir, catalog, board) = catalog(r#"["iBSS", "iBEC"]"#, "im4p");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let mut plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        encrypted_inputs(&mut plan, &store);
        let manifest = im4m(dir.path(), b"test");
        assert_eq!(plan.input_names(), ["iBSS", "iBEC", "DeviceTree"]);
        // Everything is in the store: nothing is asked of the network.
        let always: orchard_cache::http::Go = std::sync::Arc::new(|| true);
        let never: orchard_cache::http::Go = std::sync::Arc::new(|| false);
        plan.fetch(&board, &store, Some(&manifest), &always).unwrap();
        plan.fetch(&board, &store, Some(&manifest), &never).unwrap();
        let pending = plan.prepare(&board, &store, &Boot { im4m: Some(&manifest), ..Boot::default() }).unwrap();
        let read: Vec<&str> = pending.inputs.keys().map(String::as_str).collect();
        let mut named = plan.input_names();
        named.sort_unstable();
        assert_eq!(read, named);
        // Not in the store, and nobody needs them: no server is asked, and
        // the fetch says it was stopped, not that the network failed.
        let empty = Store::open(Some(&dir.path().join("empty"))).unwrap();
        let ended = plan.fetch(&board, &empty, Some(&manifest), &never).unwrap_err();
        assert!(orchard_cache::http::stopped(&ended), "{ended}");
        let ended = crate::ramdisk::fetch_url_while(&empty, &board, "https://example.invalid/restore.ipsw", &mut |_, _| {}, &never).unwrap_err();
        assert!(orchard_cache::http::stopped(&ended), "{ended}");
    }

    #[test]
    fn missing_keys_are_prepared_before_any_device_operation_and_require_pins() {
        let (dir, catalog, board) = catalog(r#"["iBSS"]"#, "im4p");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let mut plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        encrypted_inputs(&mut plan, &store);
        let manifest = im4m(dir.path(), b"test");
        let boot = Boot { im4m: Some(&manifest), ..Boot::default() };
        let mut prepared = plan.prepare(&board, &store, &boot).unwrap();
        assert_eq!(prepared.missing.len(), 2);
        prepared.check_acquisition().unwrap();
        prepared.missing[0].pinned = false;
        assert!(prepared.check_acquisition().is_err());
        assert!(prepared
            .finish(&store)
            .unwrap_err()
            .hint
            .unwrap()
            .contains("--device-keys"));
    }

    /// Plain board data names no chain: the `iboot` chain is the board's,
    /// on a 32-bit chip as on a 64-bit one.
    #[test]
    fn plain_data_plans_the_iboot_chain_unasked() {
        for (format, stages) in [("img3", r#"["iBSS", "iBEC"]"#), ("im4p", r#"["iBSS"]"#)] {
            let (dir, catalog, _) = catalog(stages, format);
            fs::write(
                dir.path().join("devices/x/boot.json"),
                r#"{"schema":1,"device":"Test1,1","firmware":[{"ipsw":{"version":"8.4.1","build":"12H321","url":"https://e/x.ipsw","bytes":1,"sha256":"00"},
                   "selected_by":"x","inputs":{"iBSS":{"ipsw":{"zip":"Firmware/dfu/iBSS"},"sha256":"11"},"iBEC":{"ipsw":{"zip":"Firmware/dfu/iBEC"},"sha256":"22"},
                   "DeviceTree":{"ipsw":{"zip":"Firmware/DeviceTree"},"sha256":"33"}}}],"methods":{}}"#,
            )
            .unwrap();
            let plan = Plan::new(&catalog, &catalog.board("x").unwrap(), None).unwrap();
            assert_eq!(plan.chain(), "iboot", "{format}");
        }
    }

    #[test]
    fn plans_both_chains() {
        assert!(plan(r#"["iBSS", "iBEC"]"#, "img3", "iboot32").is_ok());
        assert!(plan(r#"["iBSS"]"#, "im4p", "iboot").is_ok());
    }

    /// A stand-in IM4M: a sequence beginning with the string `IM4M`.
    fn im4m(dir: &std::path::Path, extra: &[u8]) -> std::path::PathBuf {
        use orchard_formats::der::{write, IA5_STRING, OCTET_STRING, SEQUENCE};
        let mut body = write(IA5_STRING, b"IM4M");
        body.extend(write(OCTET_STRING, extra));
        let path = dir.join(format!("{}.im4m", extra.len()));
        fs::write(&path, write(SEQUENCE, &body)).unwrap();
        path
    }

    #[test]
    fn a_built_recipe_comes_from_the_cache_without_firmware_or_keys() {
        let (dir, catalog, board) = catalog(r#"["iBSS"]"#, "im4p");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let manifest = im4m(dir.path(), b"");
        let boot = Boot {
            im4m: Some(&manifest),
            ..Boot::default()
        };
        let plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        let key = CacheKey::Origin(plan.made_from(Some(&fs::read(&manifest).unwrap())));
        assert!(cached(&store, &key).unwrap().is_none());

        // As a first build leaves them. The firmware's address resolves
        // nowhere and there is no key file, so only the cache can answer.
        let built = vec![
            ("ibss.img4".to_owned(), b"stage".to_vec()),
            ("devicetree.img4".to_owned(), b"tree".to_vec()),
        ];
        cache(&store, &key, &built).unwrap();
        assert_eq!(plan.images(&board, &store, &boot).unwrap(), built);

        let out = dir.path().join("out");
        let written = plan.build(&board, &store, &boot, &out).unwrap();
        assert_eq!(written[0].destination, "ibss.img4");
        assert_eq!(fs::read(out.join("devicetree.img4")).unwrap(), b"tree");

        // A cached file that is gone or damaged means building again.
        let tree = store::sha256(b"tree");
        fs::write(store.dir().join(format!("files/sha256-{tree}")), b"bad").unwrap();
        assert!(cached(&store, &key).unwrap().is_none());
    }

    #[test]
    fn img4_build_keeps_the_patched_ibss_raw_and_caches_both_forms() {
        use orchard_formats::der;
        for stages in [r#"["iBSS"]"#, r#"["iBSS", "iBEC"]"#] {
            let (dir, catalog, board) = catalog(stages, "im4p");
            let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
            let manifest = im4m(dir.path(), b"test");
            let manifest_bytes = fs::read(&manifest).unwrap();
            let mut plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
            plan.stages[0].steps = vec![BootStep {
                name: "bytes".into(),
                params: serde_json::from_str(
                    r#"{"offset":"0x0","original":"6161","replacement":"6262"}"#,
                )
                .unwrap(),
            }];
            // Real decoding, patching and wrapping, with cached IPSW inputs.
            for input in plan.recipe.inputs.values() {
                let wrapped = img4::wrap(b"ibss", b"aa payload", &manifest_bytes).unwrap();
                let outer = der::read(&wrapped).unwrap();
                let fields = der::items(outer.body).unwrap();
                let key = CacheKey::Origin(format!(
                    "ipsw {}, {}",
                    plan.recipe.ipsw.sha256, input.location
                ));
                store.put(&key, fields[1].encoded).unwrap();
            }
            let boot = Boot {
                im4m: Some(&manifest),
                ..Boot::default()
            };
            let files = plan.images(&board, &store, &boot).unwrap();
            let raw = &files.iter().find(|(n, _)| n == "ibss.raw").unwrap().1;
            assert_eq!(raw, b"bb payload");
            let wrapped = &files.iter().find(|(n, _)| n == "ibss.img4").unwrap().1;
            let outer = der::read(wrapped).unwrap();
            let fields = der::items(outer.body).unwrap();
            assert_eq!(img4::decode(fields[1].encoded, None, 1024).unwrap(), *raw);
            assert!(!files.iter().any(|(n, _)| n == "ibec.raw"));
            assert_eq!(plan.images(&board, &store, &boot).unwrap(), files);
            let out = dir.path().join("out");
            plan.build(&board, &store, &boot, &out).unwrap();
            assert_eq!(fs::read(out.join("ibss.raw")).unwrap(), *raw);
        }
    }

    /// The test board's firmware also offers SmartIO's (Apple's SIO
    /// component), and lists `loaded` as what iBoot loads.
    fn with_loaded(dir: &std::path::Path, loaded: &str) {
        let json = dir.join("devices/x/boot.json");
        let text = fs::read_to_string(&json).unwrap().replace(
            r#""Firmware/DeviceTree"}}}"#,
            &format!(
                r#""Firmware/DeviceTree"}}}},"SIO":{{"ipsw":{{"zip":"Firmware/SmartIOFirmware_ASCv2.im4p"}}}}}},"loaded_by_iboot":{loaded}"#
            ),
        );
        fs::write(&json, text).unwrap();
    }

    #[test]
    fn firmware_iboot_loads_is_checked_when_planned() {
        let (dir, catalog, board) = catalog(r#"["iBSS"]"#, "im4p");
        let plain = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        assert!(plain.loaded_by_iboot.is_empty());
        with_loaded(dir.path(), r#"["SIO"]"#);
        let board = catalog.board("x").unwrap();
        let plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        assert_eq!(plan.loaded_by_iboot, ["SIO"]);
        // It is part of what the files are cached under, only where listed.
        let key = plan.made_from(Some(b"m"));
        let line = key.lines().find(|l| l.starts_with("loaded by iBoot SIO, ")).unwrap();
        assert!(line.contains("Firmware/SmartIOFirmware_ASCv2.im4p"));
        assert_ne!(key, plain.made_from(Some(b"m")));
        assert!(!plain.made_from(Some(b"m")).contains("loaded by iBoot"));

        for (loaded, message) in [
            (r#"["Missing"]"#, "Missing: boot input needs an archive member"),
            (r#"["iBSS"]"#, "iBSS: not an input iBoot can load as firmware"),
            (r#"["DeviceTree"]"#, "DeviceTree: not an input iBoot can load as firmware"),
            (r#"["SIO","SIO"]"#, "SIO: iBoot loads the same firmware twice"),
        ] {
            let (dir, data, _) = self::catalog(r#"["iBSS"]"#, "im4p");
            with_loaded(dir.path(), loaded);
            let e = Plan::new(&data, &data.board("x").unwrap(), Some("iboot")).map(|_| ()).unwrap_err();
            assert_eq!((e.code, e.message.as_str()), (Code::Format, message), "{loaded}");
        }
        // The 32-bit iBoot is given no firmware.
        let (dir, data, _) = self::catalog(r#"["iBSS", "iBEC"]"#, "img3");
        with_loaded(dir.path(), r#"["SIO"]"#);
        let e = Plan::new(&data, &data.board("x").unwrap(), Some("iboot32")).map(|_| ()).unwrap_err();
        assert_eq!(e.code, Code::Unsupported);
    }

    /// Every 64-bit board of an orchard checkout (`ORCHARD_TEST_DATA`) whose
    /// default boot route is ibss (routes.toml) plans the patched iBoot it
    /// starts.
    #[test]
    fn every_board_that_starts_by_ibss_by_default_plans_its_iboot() {
        use crate::routes::{self, Kind};
        let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let catalog = Catalog::open(std::path::Path::new(&dir)).unwrap();
        let routes = routes::read(&catalog).unwrap();
        for name in catalog.boards().unwrap() {
            let board = catalog.board(&name).unwrap();
            let Ok(chip) = catalog.board_chip(&board) else { continue };
            // The 64-bit chips (IMG4); the 32-bit boards' route has its own checks.
            if chip.image_format != "im4p" {
                continue;
            }
            let Ok(route) = routes.pick_on(Kind::Boot, &chip, &board, None, None) else { continue };
            if route.name == "ibss" {
                Plan::new(&catalog, &board, Some("iboot")).unwrap_or_else(|e| panic!("{name}: {e}"));
            }
        }
    }

    /// Every board of an orchard checkout (`ORCHARD_TEST_DATA`) that lists
    /// firmware for iBoot to load plans its `iboot` chain with that list.
    #[test]
    fn every_board_of_an_orchard_checkout_plans_what_iboot_loads() {
        let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let catalog = Catalog::open(std::path::Path::new(&dir)).unwrap();
        let mut planned = Vec::new();
        for name in catalog.boards().unwrap() {
            let board = catalog.board(&name).unwrap();
            let Ok(data) = board.boot_data() else { continue };
            for firmware in data.firmware.values().filter(|f| !f.loaded_by_iboot.is_empty()) {
                let plan = Plan::new(&catalog, &board, Some("iboot")).unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(plan.loaded_by_iboot, firmware.loaded_by_iboot, "{name}");
                planned.push(name.clone());
            }
        }
        eprintln!("boards whose iBoot loads firmware: {planned:?}");
    }

    #[test]
    fn firmware_iboot_loads_is_wrapped_with_its_own_type() {
        use orchard_formats::der::{self, write, IA5_STRING, OCTET_STRING, SEQUENCE};
        let (dir, catalog, _) = catalog(r#"["iBSS"]"#, "im4p");
        with_loaded(dir.path(), r#"["SIO"]"#);
        let board = catalog.board("x").unwrap();
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let manifest = im4m(dir.path(), b"test");
        let manifest_bytes = fs::read(&manifest).unwrap();
        let mut plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        plan.stages[0].steps.clear();
        // As the IPSW has it: an unencrypted, uncompressed `siof` container.
        let smartio = write(
            SEQUENCE,
            &[
                write(IA5_STRING, b"IM4P"),
                write(IA5_STRING, b"siof"),
                write(IA5_STRING, b"1.0.0"),
                write(OCTET_STRING, b"coprocessor firmware"),
            ]
            .concat(),
        );
        for (name, input) in &plan.recipe.inputs {
            let bytes = if name == "SIO" {
                smartio.clone()
            } else {
                let wrapped = img4::wrap(b"ibss", b"payload", &manifest_bytes).unwrap();
                der::items(der::read(&wrapped).unwrap().body).unwrap()[1].encoded.to_vec()
            };
            let key = CacheKey::Origin(format!("ipsw {}, {}", plan.recipe.ipsw.sha256, input.location));
            store.put(&key, &bytes).unwrap();
        }
        let boot = Boot { im4m: Some(&manifest), ..Boot::default() };
        let files = plan.images(&board, &store, &boot).unwrap();
        let names: Vec<_> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["ibss.img4", "ibss.raw", "devicetree.img4", "trustcache.img4", "firmware-SIO.img4", "im4m.der"]
        );
        assert_eq!(loaded_name(names[4]), Some("SIO"));
        assert_eq!(loaded_name("trustcache.img4"), None);
        let wrapped = &files[4].1;
        assert_eq!(*wrapped, img4::wrap(b"siof", b"coprocessor firmware", &manifest_bytes).unwrap());
        let fields = der::items(der::read(wrapped).unwrap().body).unwrap();
        assert_eq!(&orchard_formats::im4p::kind(fields[1].encoded).unwrap(), b"siof");
        // Built once, then from the cache.
        assert_eq!(plan.images(&board, &store, &boot).unwrap(), files);
    }

    /// Apple's device tree for a 32-bit iBEC: decrypted with the board
    /// data's key where it has one, else as the firmware has it, marked so.
    #[test]
    fn the_img3_device_tree_is_decrypted_where_its_key_is_known() {
        let (dir, catalog, board) = catalog(r#"["iBSS","iBEC"]"#, "img3");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let mut plan = Plan::new(&catalog, &board, Some("iboot32")).unwrap();
        let key = Key { iv: [9; 16], key: vec![7; 32] };
        let mut payload = vec![b'a'; 16];
        key.encrypt(&mut payload).unwrap();
        let mut body = b"GABK".to_vec();
        body.extend(68u32.to_le_bytes());
        body.extend(56u32.to_le_bytes());
        body.extend(1u32.to_le_bytes());
        body.extend(256u32.to_le_bytes());
        body.extend([2; 48]);
        body.extend(b"ATAD");
        body.extend(28u32.to_le_bytes());
        body.extend(16u32.to_le_bytes());
        body.extend(payload);
        let mut tree = b"3gmI".to_vec();
        tree.extend((20 + body.len() as u32).to_le_bytes());
        tree.extend((body.len() as u32).to_le_bytes());
        tree.extend([0; 4]);
        tree.extend(b"ertd");
        tree.extend(body);
        let hash = store::sha256(&tree);
        plan.recipe.inputs.get_mut("DeviceTree").unwrap().sha256 = Some(hash.clone());
        store.put(&CacheKey::Sha256(hash), &tree).unwrap();

        assert_eq!(plan.img3_devicetree(&board, &store, None).unwrap(), (tree.clone(), false));
        let encode = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let public = crate::catalog::PublicKey { kind: "img3".into(), key: encode(&key.key), iv: encode(&key.iv), source: "generated test".into() };
        plan.public_keys.insert("Firmware/DeviceTree".into(), public);
        let (plain, decrypted) = plan.img3_devicetree(&board, &store, None).unwrap();
        assert!(decrypted);
        let image = img3::Image::parse(&plain).unwrap();
        assert!(!image.encrypted);
        assert_eq!(image.decode(None).unwrap(), vec![b'a'; 16]);
    }

    /// An IMG3 file of type `kind` (as stored, reversed) with `data`,
    /// encrypted with `key` where one is given.
    fn img3_of(kind: &[u8; 4], data: &[u8], key: Option<&Key>) -> Vec<u8> {
        let mut payload = data.to_vec();
        payload.resize(data.len().div_ceil(16) * 16, 0);
        let mut body = Vec::new();
        if let Some(key) = key {
            key.encrypt(&mut payload).unwrap();
            body.extend(b"GABK");
            body.extend(68u32.to_le_bytes());
            body.extend(56u32.to_le_bytes());
            body.extend(1u32.to_le_bytes());
            body.extend(256u32.to_le_bytes());
            body.extend([2; 48]);
        }
        body.extend(b"ATAD");
        body.extend((12 + payload.len() as u32).to_le_bytes());
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(payload);
        let mut image = b"3gmI".to_vec();
        image.extend((20 + body.len() as u32).to_le_bytes());
        image.extend((body.len() as u32).to_le_bytes());
        image.extend([0; 4]);
        image.extend(kind);
        image.extend(body);
        image
    }

    /// A 32-bit board's restore system: each file decrypted with the board
    /// data's public key and not encrypted any more, the program with the
    /// token behind it where restored_external was, the rest of the ramdisk
    /// as it was. Without a key, or with a program that finds no room,
    /// nothing is made.
    #[test]
    fn the_32_bit_restore_system_carries_the_program_unencrypted() {
        use orchard_formats::hfs::{Entry, Kind, Meta, Volume};
        let (dir, catalog, board) = catalog(r#"["iBSS","iBEC"]"#, "img3");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let mut plan = Plan::new(&catalog, &board, Some("iboot32")).unwrap();
        let key = Key { iv: [9; 16], key: vec![7; 32] };
        let meta = Meta { mode: 0o755, ..Meta::default() };
        let entry = |path: &str, kind| Entry { path: path.into(), meta, kind };
        let entries = [
            entry("/", Kind::Folder),
            entry("/usr", Kind::Folder),
            entry("/usr/local", Kind::Folder),
            entry("/usr/local/bin", Kind::Folder),
            entry("/usr/local/bin/other", Kind::File(vec![9; 5000])),
            entry("/usr/local/bin/restored_external", Kind::File(vec![1; 20_000])),
        ];
        let options = orchard_formats::hfs_write::Options { name: "Restore".into(), block_size: 4096, created: 1, modified: 2, finder: [0; 32], min_size: 0, slack: 0 };
        let disk = orchard_formats::hfs_write::write(&entries, &options).unwrap();
        let files = [("RestoreRamDisk", b"ksdr", disk.clone()), ("DeviceTree", b"ertd", vec![b'd'; 33]), ("RestoreKernelCache", b"lnrk", vec![b'k'; 100])];
        for (name, kind, data) in &files {
            let image = img3_of(kind, data, Some(&key));
            let hash = store::sha256(&image);
            plan.recipe.inputs.get_mut(*name).unwrap().sha256 = Some(hash.clone());
            store.put(&CacheKey::Sha256(hash), &image).unwrap();
        }
        let token = "0123456789abcdef".repeat(4);
        let program = vec![5; 9000];
        let no_key = plan.img3_restore(&board, &store, None, &program, &token).unwrap_err();
        assert!(no_key.to_string().contains("no key for the RestoreRamDisk"), "{no_key}");

        let encode = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        for member in ["ramdisk.dmg", "Firmware/DeviceTree", "kernelcache"] {
            let public = crate::catalog::PublicKey { kind: "img3".into(), key: encode(&key.key), iv: encode(&key.iv), source: "generated test".into() };
            plan.public_keys.insert(member.into(), public);
        }
        let made = plan.img3_restore(&board, &store, None, &program, &token).unwrap();
        let payload = |bytes: &[u8], kind: &[u8; 4]| {
            let image = img3::Image::parse(bytes).unwrap();
            assert!(!image.encrypted && &bytes[16..20] == kind);
            image.decode(None).unwrap()
        };
        assert_eq!(payload(&made.devicetree, b"ertd"), vec![b'd'; 33]);
        assert_eq!(payload(&made.kernel, b"lnrk"), vec![b'k'; 100]);
        let ramdisk = payload(&made.ramdisk, b"ksdr");
        assert_eq!(ramdisk.len(), disk.len());
        let mut volume = Volume::open(&ramdisk[..], 0).unwrap();
        assert_eq!(volume.read(RESTORED).unwrap(), [&program[..], b"ORCHARD-TOKEN=", token.as_bytes()].concat());
        assert_eq!(volume.read("usr/local/bin/other").unwrap(), vec![9; 5000]);

        // A program larger than the file it replaces, in a ramdisk with no
        // free block.
        let large = plan.img3_restore(&board, &store, None, &vec![5; 40_000], &token).unwrap_err();
        assert_eq!(large.code, Code::TooLarge, "{large}");
    }

    /// With a real restore ramdisk (`ORCHARD_TEST_RAMDISK32`, an IMG3 file
    /// that is not encrypted) and the built program
    /// (`ORCHARD_TEST_PROGRAM32`): the program goes in, with the token, and
    /// reads back. `ORCHARD_TEST_RAMDISK32_OUT` keeps the changed volume.
    #[test]
    fn a_real_32_bit_restore_ramdisk_takes_the_program() {
        let (Ok(ramdisk), Ok(program)) = (std::env::var("ORCHARD_TEST_RAMDISK32"), std::env::var("ORCHARD_TEST_PROGRAM32")) else {
            eprintln!("ORCHARD_TEST_RAMDISK32 and ORCHARD_TEST_PROGRAM32 are not set; no real ramdisk to change");
            return;
        };
        let (bytes, program) = (fs::read(ramdisk).unwrap(), fs::read(program).unwrap());
        let mut disk = img3::Image::parse(&bytes).unwrap().decode(None).unwrap();
        let before = disk.clone();
        let with_token = [&program[..], b"ORCHARD-TOKEN=", "0123456789abcdef".repeat(4).as_bytes()].concat();
        let replaced = orchard_formats::hfs_edit::replace(&mut disk, RESTORED, &with_token).unwrap_or_else(|_| panic!("the program finds no room"));
        eprintln!("compressed: {}, takes {} of {} bytes, {} added", replaced.compressed.is_some(), replaced.takes, replaced.had, replaced.added);
        let mut volume = orchard_formats::hfs::Volume::open(&disk[..], 0).unwrap();
        assert_eq!(volume.read(RESTORED).unwrap(), with_token);
        assert_eq!(disk.len(), before.len());
        if let Ok(out) = std::env::var("ORCHARD_TEST_RAMDISK32_OUT") {
            fs::write(out, &disk).unwrap();
        }
    }

    #[test]
    fn the_cache_tells_recipes_manifests_and_chains_apart() {
        let (dir64, catalog64, board64) = catalog(r#"["iBSS"]"#, "im4p");
        let iboot = Plan::new(&catalog64, &board64, Some("iboot")).unwrap();
        let (dir, catalog, board) = catalog(r#"["iBSS", "iBEC"]"#, "img3");
        let iboot32 = Plan::new(&catalog, &board, Some("iboot32")).unwrap();
        let (one, other) = (b"one".as_slice(), b"other".as_slice());
        let keys = [
            iboot32.made_from(None),
            iboot.made_from(Some(one)),
            iboot.made_from(Some(other)),
        ];
        assert!(keys[0] != keys[1] && keys[1] != keys[2]);
        assert_eq!(keys[1], iboot.made_from(Some(one)));
        assert!(keys[1].starts_with(&format!("boot firmware, build code {BUILD}\n")));

        // Another patch step for the same stage is another build.
        let json = dir64.path().join("devices/x/boot.json");
        let text = fs::read_to_string(&json).unwrap().replace(
            r#"[{"step":"hbootpatcher"}]"#,
            r#"[{"step":"hbootpatcher"},{"step":"bytes","offset":"0x4","original":"aa","replacement":"bb"}]"#,
        );
        fs::write(&json, text).unwrap();
        let patched = Plan::new(&catalog64, &catalog64.board("x").unwrap(), Some("iboot")).unwrap();
        assert_ne!(patched.made_from(Some(one)), keys[1]);

        // A recorded output hash is checked on what the cache returns too.
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let mut checked = iboot32;
        checked
            .outputs
            .insert("ibss.raw".into(), store::sha256(b"expected"));
        let key = CacheKey::Origin(checked.made_from(None));
        cache(&store, &key, &[("ibss.raw".into(), b"other".to_vec())]).unwrap();
        let e = checked
            .images(&board, &store, &Boot::default())
            .err()
            .unwrap();
        assert_eq!(e.message, "built ibss.raw does not match the recorded hash");
    }

    #[test]
    fn an_img3_chain_needs_two_stages() {
        let e = plan(r#"["iBSS"]"#, "img3", "iboot32").unwrap_err();
        assert_eq!(e.code, Code::Format);
    }

    #[test]
    fn unknown_chain_lists_the_offered_ones() {
        let e = plan(r#"["iBSS"]"#, "im4p", "sideload").unwrap_err();
        assert_eq!(e.code, Code::NotFound);
        assert!(e.hint.unwrap().contains("iboot"));
    }

    #[test]
    fn bytes_step_checks_and_replaces() {
        let params =
            serde_json::from_str(r#"{"offset":"0x4","original":"aabb","replacement":"ccdd"}"#)
                .unwrap();
        let out = bytes_patch(&params, &[0, 1, 2, 3, 0xaa, 0xbb, 6, 7]).unwrap();
        assert_eq!(out, [0, 1, 2, 3, 0xcc, 0xdd, 6, 7]);
        // A mismatch at the offset is refused, not silently applied.
        let e = bytes_patch(&params, &[0; 8]).unwrap_err();
        assert_eq!(e.code, Code::Format);
    }

    #[test]
    fn cascadia_anchor_requires_explicit_args_but_no_output_hash() {
        let dir = tempfile::tempdir().unwrap();
        let chips = dir.path().join("chips");
        fs::create_dir_all(&chips).unwrap();
        fs::write(
            chips.join("c.toml"),
            "cpid = 0x8020\nname = \"A12\"\nsoc = \"t8020\"\nstages = [\"iBSS\"]\nimage_format = \"im4p\"\n",
        )
        .unwrap();
        let board = dir.path().join("devices/x");
        fs::create_dir_all(&board).unwrap();
        fs::write(
            board.join("device.toml"),
            "[device]\nname = \"X\"\n[match.dfu]\nchip = 0x8020\nboard = 0x02\n",
        )
        .unwrap();
        fs::write(
            board.join("boot.json"),
            r#"{"schema":2,"device":"iPhone11,8","firmware":{"22H374":{"version":"18.7.10","url":"https://e/x.ipsw","bytes":1,"sha256":"00","inputs":{"iBSS":{"ipsw":{"zip":"a"}},"DeviceTree":{"ipsw":{"zip":"b"}}}}},
               "chains":{"iboot":[{"firmware":"22H374","patch":{"iBSS":[{"step":"cascadia-anchor"}]},"source":"s"}]}}"#,
        )
        .unwrap();
        let catalog = Catalog::open(dir.path()).unwrap();
        let e = Plan::new(&catalog, &catalog.board("x").unwrap(), None)
            .map(|_| ())
            .unwrap_err();
        assert_eq!(e.code, Code::Format);
        assert!(e.message.contains("boot_args"));
        let path = board.join("boot.json");
        let text = fs::read_to_string(&path).unwrap().replace(
            r#"{"step":"cascadia-anchor"}"#,
            r#"{"step":"cascadia-anchor","boot_args":"-v wdt=-1 serial=3"}"#,
        );
        fs::write(path, text).unwrap();
        let plan = Plan::new(&catalog, &catalog.board("x").unwrap(), None).unwrap();
        assert!(plan.outputs.is_empty());
        assert_eq!(plan.stages[0].steps[0].name, "cascadia-anchor");
    }

    /// Synthetic ARM64 instructions matching the three independent anchors.
    fn anchor_image() -> Vec<u8> {
        let mut data = vec![0xcc; 0x1100];
        let words = [
            (0x100, 0x540007c1u32),
            (0x104, 0xaa1403e0),
            (0x120, 0xa94d7bfd),
            (0x200, 0x90000002),
            (0x204, 0x91240042),
            (0x300, 0xaa1403e0),
            (0x304, 0xaa1503e3),
            (0x308, 0x94000001),
            (0x30c, 0x340003a0),
            (0x310, 0x51007b75),
            (0x314, 0x14000001),
            (0x380, 0x910083e8),
            (0x384, 0x9100c119),
            (0x500, 0x90000002),
            (0x504, 0x91220042),
            (0x508, 0x910003e0),
            (0x50c, 0x52808001),
            (0x510, 0x94000001),
        ];
        for (offset, word) in words {
            data[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
        }
        let anchor = b"Unknown ASN1 type %llu\n\0";
        data[0x900..0x900 + anchor.len()].copy_from_slice(anchor);
        data[0x87f..0x883].copy_from_slice(b"\0%s\0");
        data[0xf00..0x1000].fill(0);
        data
    }

    #[test]
    fn anchor_builds_wrap_and_cache_without_output_hashes_and_args_change_the_cache_key() {
        use orchard_formats::der;
        let (dir, catalog, board) = catalog(r#"["iBSS"]"#, "im4p");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let manifest = im4m(dir.path(), b"synthetic");
        let manifest_bytes = fs::read(&manifest).unwrap();
        let boot = Boot {
            im4m: Some(&manifest),
            ..Boot::default()
        };
        let mut plan = Plan::new(&catalog, &board, Some("iboot")).unwrap();
        let original = anchor_image();
        for (name, input) in &plan.recipe.inputs {
            let bytes = if name == "iBSS" {
                original.as_slice()
            } else {
                b"tree"
            };
            let wrapped = img4::wrap(b"ibss", bytes, &manifest_bytes).unwrap();
            let fields = der::items(der::read(&wrapped).unwrap().body).unwrap();
            let key = CacheKey::Origin(format!(
                "ipsw {}, {}",
                plan.recipe.ipsw.sha256, input.location
            ));
            store.put(&key, fields[1].encoded).unwrap();
        }
        let mut prior_key = None;
        for args in ["-v wdt=-1 serial=3", "-v wdt=-1"] {
            plan.stages[0].steps = vec![BootStep {
                name: "cascadia-anchor".into(),
                params: [("boot_args".into(), serde_json::Value::String(args.into()))]
                    .into_iter()
                    .collect(),
            }];
            assert!(plan.outputs.is_empty());
            let cache_key = plan.made_from(Some(&manifest_bytes));
            assert_ne!(prior_key.as_ref(), Some(&cache_key));
            prior_key = Some(cache_key);
            let files = plan.images(&board, &store, &boot).unwrap();
            let raw = &files.iter().find(|(name, _)| name == "ibss.raw").unwrap().1;
            assert_eq!(raw, &iboot::anchor::patch(&original, args).unwrap());
            assert_eq!(plan.images(&board, &store, &boot).unwrap(), files);
            // The next named step sees the patched bytes, in recipe order.
            let mut steps = plan.stages[0].steps.clone();
            steps.push(BootStep {
                name: "bytes".into(),
                params: serde_json::from_str(
                    r#"{"offset":"0x104","original":"000080d2","replacement":"1f2003d5"}"#,
                )
                .unwrap(),
            });
            let chained = apply_steps(&original, &steps, "").unwrap();
            assert_eq!(&chained[0x104..0x108], &[0x1f, 0x20, 0x03, 0xd5]);
        }
    }

    #[test]
    fn anchor_parameters_are_checked_before_patching() {
        for params in [
            r#"{}"#,
            r#"{"boot_args":3}"#,
            r#"{"boot_args":""}"#,
            r#"{"boot_args":"-v","serial":true}"#,
            r#"{"boot_args":"%s"}"#,
        ] {
            let params = serde_json::from_str(params).unwrap();
            assert_eq!(anchor_args(&params).unwrap_err().code, Code::Format);
        }
        let params = serde_json::from_str(r#"{"boot_args":"-v"}"#).unwrap();
        let error = apply_step("cascadia-anchor", &params, &[], "").unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(error.message.contains("ASN1"));
    }

    /// Two boards on different chips each get the flow their chip's format
    /// allows; the 32-bit chain is refused on the 64-bit chip.
    #[test]
    fn each_board_is_planned_by_its_own_chip() {
        let (dir, _, _) = catalog(r#"["iBSS", "iBEC"]"#, "img3");
        fs::write(
            dir.path().join("chips/d.toml"),
            "cpid = 0x8030\nname = \"A13\"\nsoc = \"t8030\"\nstages = [\"iBSS\"]\nimage_format = \"im4p\"\n",
        )
        .unwrap();
        let y = dir.path().join("devices/y");
        fs::create_dir_all(&y).unwrap();
        fs::write(
            y.join("device.toml"),
            "[device]\nname = \"Y\"\n[match.dfu]\nchip = 0x8030\nboard = 0x02\n",
        )
        .unwrap();
        fs::write(
            y.join("boot.json"),
            format!(
                r#"{{"schema":2,"device":"Test1,2","firmware":{{{FW}}},
                   "chains":{{"iboot":[{{"firmware":"12H321","patch":{{"iBSS":[{{"step":"hbootpatcher"}}]}},"source":"s"}}]}}}}"#
            ),
        )
        .unwrap();
        let catalog = Catalog::open(dir.path()).unwrap();
        let (x, y) = (catalog.board("x").unwrap(), catalog.board("y").unwrap());
        assert!(Plan::new(&catalog, &x, Some("iboot32")).is_ok());
        assert!(Plan::new(&catalog, &y, Some("iboot")).is_ok());
    }
}
