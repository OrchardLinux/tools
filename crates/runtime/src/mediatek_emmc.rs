//! Installing onto a MediaTek board's whole eMMC: the Fire TV Stick (2nd
//! generation, tank). Best effort, untested on a stick (orchard
//! docs/bring-up/tank.md, Install): the only unit's eMMC is dead.
//!
//! The install system comes up as for any install (the `mediatek-brom`
//! route); this computer then works on the stick over its USB network, as
//! root with its own key (the add-on lets it in, [`add_on_keys`]), with
//! `dd`, orchard's `orchard-write` and `orchard-emmc`. The steps are
//! amonet's order (a stick stopped at any point comes up in the boot ROM's
//! download mode next time), [`install`]:
//!
//! 1. check it is a tank we know, and that the RPMB key made from its CID
//!    authenticates the eMMC's answer ([`check`]): nothing written before;
//! 2. back the stick up into its folder on this computer ([`backup`]);
//! 3. wipe the preloader at the start of boot0 (EMMC_BOOT stays);
//! 4. reset the anti-rollback data in RPMB block 0, read back;
//! 5. the LK payload at boot0 + 0x80000;
//! 6. Amazon's old TZ (TEE1, TEE2) and LK (UBOOT) from Amazon's own update;
//! 7. our boot image to `boot`, the install system to `recovery`, each
//!    behind the fake header;
//! 8. the root into `userdata` as an install writes it (orchard-write, then
//!    the finishing program, which installs the root's kernel package where
//!    OrchardLinux/packages publishes one), and MISC cleared; the root gets
//!    /etc/orchard/android-boot first ([`boot_config`]), so its
//!    `boot-entries sync` makes the boot image again on the stick (orchard's
//!    android-boot, with the splash), at the install and on every kernel
//!    update after it;
//! 9. the preloader back, and the stick restarted.
//!
//! Every pure part takes a [`Stick`], so the order and the refusals are
//! tested against a fake one; [`Ssh`] is the stick over its USB network.
//!
//! The flow's entries are [`size`] (step 1, for 11.8f's size) and [`run`]:
//! everything from a running install system to the stick restarting into
//! the installed system, its [`Progress`] as 12.1's events ([`flow_event`]).
use crate::exec::Executor;
use orchard_boards::catalog::{Catalog, Chain, Emmc, Window};
use orchard_boards::data::archive::Archive;
use orchard_boards::install_env;
use orchard_cache::http::Http;
use orchard_cache::store::{sha256, Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_flow::Device;
use orchard_formats::{android_boot, fdt, gpt, idme, rpmb, sej};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const SECTOR: u64 = 512;
/// The preloader's header lies in the first 8 sectors of boot0; without it
/// the boot ROM finds no preloader and waits in download mode (amonet).
const PRELOADER_HEAD: u64 = 8 * SECTOR;
/// GPT: the protective MBR, the header and 32 sectors of entries.
const GPT_SECTORS: u64 = 34;

/// One of the eMMC's hardware partitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    User,
    Boot0,
    Boot1,
}

impl Area {
    fn node(self) -> &'static str {
        match self {
            Area::User => "/dev/mmcblk0",
            Area::Boot0 => "/dev/mmcblk0boot0",
            Area::Boot1 => "/dev/mmcblk0boot1",
        }
    }
}

/// How far the install has got, for the flow's Installing screen (12.1):
/// the backup first, then the writing, then the finishing program's steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// A step, for the run log.
    Said(String),
    /// The backup to this computer, in percent. Nothing is written yet.
    Backup(u8),
    /// The writing onto the eMMC, in percent (the root's image, the most of
    /// it). From the first of these on, the stick is no longer as it was.
    Writing(u8),
    /// The root's image is written; the finishing program runs.
    Written,
    /// One of the finishing program's steps is done (its name).
    Step(String),
}

/// The flow's event for a [`Progress`]; None for a line of the log only.
/// The writing starts at 1 %: 0 % is still the backup's (12.1).
pub fn flow_event(progress: &Progress) -> Option<orchard_flow::Event> {
    use orchard_flow::Event;
    match progress {
        Progress::Said(_) => None,
        Progress::Backup(p) => Some(Event::BackupProgress((*p).min(100))),
        Progress::Writing(p) => Some(Event::InstallProgress((*p).clamp(1, 100))),
        Progress::Written => Some(Event::Streamed),
        Progress::Step(step) => Some(Event::InstallStep(step.clone())),
    }
}

/// What the install does on the stick. Offsets and lengths are bytes, whole
/// sectors; a write is read back and compared before it returns.
pub trait Stick {
    fn read(&mut self, area: Area, offset: u64, bytes: u64) -> Result<Vec<u8>>;
    fn write(&mut self, area: Area, offset: u64, data: &[u8]) -> Result<()>;
    fn size(&mut self, area: Area) -> Result<u64>;
    /// The eMMC's CID, 16 bytes as Linux shows them.
    fn cid(&mut self) -> Result<[u8; 16]>;
    /// `orchard-emmc mmio` over `window` with `script`; what it printed.
    fn mmio(&mut self, window: &Window, script: &str) -> Result<String>;
    /// RPMB frames: a request and `Some(count)` answers back, or `None` for
    /// an authenticated write whose result frame comes back.
    fn rpmb(&mut self, frames: &[u8], read: Option<u32>) -> Result<Vec<u8>>;
    /// The root image into the partition and the finishing program run on
    /// it, as the install receiver does (orchard docs/install-protocol.md,
    /// Stream and the finishing steps). `progress` hears how much of the
    /// image is written, then the finishing program's steps.
    fn root(&mut self, job: &RootJob, progress: &mut dyn FnMut(Progress)) -> Result<()>;
    /// Restarts the stick, from its eMMC.
    fn restart(&mut self) -> Result<()>;
}

/// What step 1 found.
#[derive(Debug, Clone)]
pub struct Survey {
    pub table: gpt::Table,
    /// The user area's size: what the dialog shows as Fire OS's.
    pub emmc_bytes: u64,
    pub idme: idme::Idme,
    pub rpmb_key: [u8; 32],
}

impl Survey {
    fn partition(&self, name: &str) -> Result<&gpt::Partition> {
        self.table
            .partitions
            .iter()
            .find(|p| p.name == name)
            .ok_or_else(|| refused(format!("the stick has no {name} partition")))
    }
}

fn refused(why: impl Into<String>) -> Error {
    Error::new(Code::Unsupported, why.into())
}

fn nonce() -> [u8; 16] {
    let mut n = [0u8; 16];
    getrandom::fill(&mut n).expect("system randomness");
    n
}

/// The RPMB key the stick's SoC makes from its eMMC's CID (amonet's method,
/// orchard_formats::rpmb), through the SEJ window of the board data.
fn rpmb_key(stick: &mut dyn Stick, emmc: &Emmc) -> Result<[u8; 32]> {
    let input = rpmb::key_input(&stick.cid()?);
    let script = sej::script(emmc.sej.base, sej::ENCRYPT, &input).map_err(format)?;
    let out = sej::result(&stick.mmio(&emmc.sej, &script)?, 32).map_err(format)?;
    Ok(rpmb::key_from_sej(&out.try_into().expect("32 bytes")))
}

fn format(e: orchard_formats::Error) -> Error {
    Error::new(Code::Format, e.0)
}

/// RPMB's write counter, the answer authenticated with `key`.
fn rpmb_counter(stick: &mut dyn Stick, key: &[u8; 32]) -> Result<u32> {
    let n = nonce();
    let answer = stick.rpmb(&rpmb::read_counter(n), Some(1))?;
    let frame = rpmb::check(&answer, rpmb::READ_COUNTER, Some(n), Some(key))
        .map_err(|e| refused(format!("RPMB: {} (the key made from the CID is not the stick's, or the eMMC refused)", e.0)))?;
    Ok(frame.counter)
}

/// RPMB block 0 as the eMMC answers an authenticated read: the frame.
fn rpmb_block0(stick: &mut dyn Stick, key: &[u8; 32]) -> Result<rpmb::Frame> {
    let n = nonce();
    let answer = stick.rpmb(&rpmb::read_data(0, n), Some(1))?;
    rpmb::check(&answer, rpmb::READ_DATA, Some(n), Some(key)).map_err(|e| refused(format!("RPMB block 0: {}", e.0)))
}

/// Step 1: is this a tank we know? GPT with the partitions the data names,
/// boot0 and boot1 as it says, the IDME readable, and the RPMB key right.
/// Nothing is written.
pub fn check(stick: &mut dyn Stick, emmc: &Emmc) -> Result<Survey> {
    let head = stick.read(Area::User, 0, GPT_SECTORS * SECTOR)?;
    let header = &head[SECTOR as usize..2 * SECTOR as usize];
    let (entries_lba, count) = gpt::entries_of(header).map_err(|e| refused(format!("the stick's GPT: {}", e.0)))?;
    let start = (entries_lba * SECTOR) as usize;
    let entries = head
        .get(start..start + count as usize * 128)
        .ok_or_else(|| refused("the stick's GPT entries lie past where they are read"))?;
    let table = gpt::parse(header, entries).map_err(|e| refused(format!("the stick's GPT: {}", e.0)))?;
    if let Some(missing) = emmc.check.partitions.iter().find(|name| !table.partitions.iter().any(|p| &p.name == *name)) {
        return Err(refused(format!("the stick's GPT has no {missing}: not a Fire TV Stick this install knows")));
    }
    let boot0 = stick.read(Area::Boot0, 0, SECTOR)?;
    if !boot0.starts_with(emmc.check.boot0.as_bytes()) {
        return Err(refused(format!("boot0 does not start with {}", emmc.check.boot0)));
    }
    let boot1 = stick.read(Area::Boot1, 0, idme::SIZE as u64)?;
    if !boot1.starts_with(emmc.check.boot1.as_bytes()) {
        return Err(refused(format!("boot1 does not start with {}", emmc.check.boot1)));
    }
    let idme = idme::parse(&boot1).map_err(|e| refused(e.0))?;
    let rpmb_key = rpmb_key(stick, emmc)?;
    rpmb_counter(stick, &rpmb_key)?;
    let emmc_bytes = stick.size(Area::User)?;
    Ok(Survey {
        table,
        emmc_bytes,
        idme,
        rpmb_key,
    })
}

/// The backup's files: (name, area, offset, bytes).
fn backup_list(survey: &Survey, boot0: u64, boot1: u64, user: u64) -> Result<Vec<(String, Area, u64, u64)>> {
    let mut out = vec![
        ("gpt.bin".to_owned(), Area::User, 0, GPT_SECTORS * SECTOR),
        // The backup GPT: its entries and header in the last 33 sectors.
        ("gpt-backup.bin".to_owned(), Area::User, user - 33 * SECTOR, 33 * SECTOR),
        ("boot0.bin".to_owned(), Area::Boot0, 0, boot0),
        ("boot1.bin".to_owned(), Area::Boot1, 0, boot1),
    ];
    for name in ["UBOOT", "TEE1", "TEE2", "boot", "recovery", "MISC"] {
        let p = survey.partition(name)?;
        out.push((format!("{name}.bin"), Area::User, p.first * SECTOR, p.blocks() * SECTOR));
    }
    Ok(out)
}

/// Step 2: the stick's boot areas, the partitions the install changes and
/// RPMB block 0, into `folder` with a manifest of their SHA-256s, each file
/// read again and checked. Returns the manifest.
pub fn backup(stick: &mut dyn Stick, survey: &Survey, folder: &Path, progress: &mut dyn FnMut(Progress)) -> Result<Value> {
    std::fs::create_dir_all(folder).context(folder.display())?;
    let (boot0, boot1) = (stick.size(Area::Boot0)?, stick.size(Area::Boot1)?);
    let mut files = serde_json::Map::new();
    let mut keep = |name: &str, data: &[u8]| -> Result<()> {
        let path = folder.join(name);
        std::fs::write(&path, data).context(path.display())?;
        let sha = sha256(data);
        if sha256(&std::fs::read(&path).context(path.display())?) != sha {
            return Err(Error::new(Code::Io, format!("the backup's {name} reads back differently")));
        }
        files.insert(name.to_owned(), json!({"bytes": data.len(), "sha256": sha}));
        Ok(())
    };
    let list = backup_list(survey, boot0, boot1, survey.emmc_bytes)?;
    // By bytes: boot0 and boot1 are most of it. RPMB's block counts as one sector.
    let total = list.iter().map(|(_, _, _, bytes)| bytes).sum::<u64>() + SECTOR;
    let mut done = 0;
    for (name, area, offset, bytes) in list {
        progress(Progress::Said(format!("Backing up {name}")));
        keep(&name, &stick.read(area, offset, bytes)?)?;
        done += bytes;
        progress(Progress::Backup((done * 100 / total) as u8));
    }
    let block = rpmb_block0(stick, &survey.rpmb_key)?;
    keep("rpmb-block0.bin", &block.data)?;
    progress(Progress::Backup(100));
    let manifest = json!({"schema": 1, "files": files, "rpmb_counter": block.counter, "emmc_bytes": survey.emmc_bytes});
    let path = folder.join("backup.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&manifest).expect("JSON")).context(path.display())?;
    Ok(manifest)
}

/// What the install writes besides the root.
pub struct Pieces {
    /// boot0's first [`PRELOADER_HEAD`] bytes as the backup has them.
    pub preloader_head: Vec<u8>,
    pub lk_payload: Vec<u8>,
    /// Amazon's old LK and TZ, from its update.
    pub lk: Vec<u8>,
    pub tz: Vec<u8>,
    /// The preloader from the same update (amonet writes the one that goes
    /// with the old LK, `flash_binary(dev, "../bin/preloader_prod.img", 0)`),
    /// written whole to boot0 at 0 as the last step; None: the stick's own
    /// head goes back.
    pub preloader: Option<Vec<u8>>,
    /// Behind the fake header already ([`android_boot::behind_fake_header`]).
    pub boot: Vec<u8>,
    pub recovery: Vec<u8>,
}

/// The root and its finishing, for [`Stick::root`].
#[derive(Debug, Clone)]
pub struct RootJob {
    /// The partition's node on the stick (`/dev/mmcblk0pN`).
    pub node: String,
    /// The release's root image (zstd) and orchard-write's map ("START
    /// COUNT" lines of 4 KiB blocks).
    pub image: PathBuf,
    pub image_bytes: u64,
    pub image_sha256: String,
    pub map: String,
    /// The finishing program's plan (install_device.py finish).
    pub plan: Value,
    /// Files the plan names, as (name in /run/orchard, bytes).
    pub files: Vec<(String, Vec<u8>)>,
}

fn write_checked(stick: &mut dyn Stick, area: Area, offset: u64, data: &[u8], room: u64, what: &str) -> Result<()> {
    if data.len() as u64 > room {
        return Err(refused(format!("{what} ({} bytes) does not fit its {room} bytes", data.len())));
    }
    let mut padded = data.to_vec();
    padded.resize(data.len().next_multiple_of(SECTOR as usize), 0);
    stick.write(area, offset, &padded)
}

fn say(progress: &mut dyn FnMut(Progress), what: &str) {
    progress(Progress::Said(what.to_owned()));
}

/// Steps 3 to 9, in amonet's order, after [`check`] and [`backup`].
pub fn install(stick: &mut dyn Stick, emmc: &Emmc, survey: &Survey, pieces: &Pieces, root: &RootJob, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    if pieces.preloader_head.len() as u64 != PRELOADER_HEAD || !pieces.preloader_head.starts_with(emmc.check.boot0.as_bytes()) {
        return Err(refused("the backup's preloader head is not boot0's"));
    }
    let part = |name: &str| survey.partition(name).map(|p| (p.first * SECTOR, p.blocks() * SECTOR));
    let (uboot, tee1, tee2, boot, recovery, misc) = (part("UBOOT")?, part("TEE1")?, part("TEE2")?, part("boot")?, part("recovery")?, part("MISC")?);
    // Everything that could refuse, before the first write.
    for (data, (_, room), what) in [
        (&pieces.lk, uboot, "LK"),
        (&pieces.tz, tee1, "TZ"),
        (&pieces.tz, tee2, "TZ"),
        (&pieces.boot, boot, "the boot image"),
        (&pieces.recovery, recovery, "the install system"),
    ] {
        if data.len() as u64 > room {
            return Err(refused(format!("{what} ({} bytes) does not fit its partition ({room} bytes)", data.len())));
        }
    }
    if pieces.lk_payload.len() as u64 > emmc.payload.size {
        return Err(refused("the LK payload does not fit its place in boot0"));
    }

    // From here on the stick is no longer as it was.
    progress(Progress::Writing(1));
    say(progress, "Removing the preloader's header from boot0");
    let mut wiped = emmc.check.boot0.as_bytes().to_vec();
    wiped.resize(PRELOADER_HEAD as usize, 0);
    stick.write(Area::Boot0, 0, &wiped)?;

    say(progress, "Resetting the anti-rollback data in RPMB");
    let counter = rpmb_counter(stick, &survey.rpmb_key)?;
    let answer = stick.rpmb(&rpmb::write_data(&survey.rpmb_key, 0, counter, [0; 256]), None)?;
    rpmb::check(&answer, rpmb::WRITE_DATA, None, Some(&survey.rpmb_key)).map_err(|e| Error::new(Code::Io, format!("RPMB write: {}", e.0)))?;
    if rpmb_block0(stick, &survey.rpmb_key)?.data != [0; 256] {
        return Err(Error::new(Code::Io, "RPMB block 0 is not zero after its reset"));
    }

    say(progress, "Writing the LK payload");
    let mut payload = pieces.lk_payload.clone();
    // The whole region: nothing of what was there reads as the payload's data.
    payload.resize(emmc.payload.size as usize, 0);
    stick.write(Area::Boot0, emmc.payload.offset, &payload)?;

    say(progress, "Writing Amazon's TZ and LK");
    write_checked(stick, Area::User, tee1.0, &pieces.tz, tee1.1, "TZ")?;
    write_checked(stick, Area::User, tee2.0, &pieces.tz, tee2.1, "TZ")?;
    write_checked(stick, Area::User, uboot.0, &pieces.lk, uboot.1, "LK")?;

    say(progress, "Writing the boot image and the install system");
    write_checked(stick, Area::User, boot.0, &pieces.boot, boot.1, "the boot image")?;
    write_checked(stick, Area::User, recovery.0, &pieces.recovery, recovery.1, "the install system")?;

    say(progress, "Writing the system");
    stick.root(root, progress)?;
    say(progress, "Clearing MISC");
    stick.write(Area::User, misc.0, &vec![0; misc.1 as usize])?;

    say(progress, "Putting the preloader back");
    match &pieces.preloader {
        Some(preloader) => stick.write(Area::Boot0, 0, preloader)?,
        None => stick.write(Area::Boot0, 0, &pieces.preloader_head)?,
    }
    say(progress, "Restarting the stick");
    stick.restart()
}

/// The stick's Bluetooth and Wi-Fi addresses: IDME's, else stable locally
/// administered ones made from the unit's id (itself made from its ME_ID).
pub fn addresses(idme: &idme::Idme, unit: &str) -> ([u8; 6], [u8; 6]) {
    let made = |what: &str| {
        let digest = sha256(format!("orchard-mediatek-{what}-{unit}").as_bytes());
        let mut out = [0u8; 6];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).expect("hex");
        }
        out[0] = (out[0] & 0xfc) | 0x02;
        out
    };
    (
        idme.address("bt_mac_addr").unwrap_or_else(|| made("bluetooth")),
        idme.address("mac_addr").unwrap_or_else(|| made("wifi")),
    )
}

fn node_mut<'a>(root: &'a mut fdt::Node, path: &str) -> Option<&'a mut fdt::Node> {
    let mut node = root;
    for name in path.split('/').filter(|p| !p.is_empty()) {
        node = node.children.iter_mut().find(|c| c.name == name)?;
    }
    Some(node)
}

/// The device tree with the stick's addresses: `local-bd-address` in the
/// Bluetooth node (little-endian, the binding's order), and a node for the
/// USB Wi-Fi on port 1 of its controller with `local-mac-address`.
pub fn with_addresses(tree: &[u8], emmc: &Emmc, bluetooth: [u8; 6], wifi: [u8; 6]) -> Result<Vec<u8>> {
    let mut tree = fdt::Tree::read(tree).map_err(format)?;
    let bt = node_mut(&mut tree.root, &emmc.identity.bluetooth)
        .ok_or_else(|| Error::new(Code::Format, format!("the device tree has no {}", emmc.identity.bluetooth)))?;
    let mut reversed = bluetooth;
    reversed.reverse();
    bt.set("local-bd-address", reversed.to_vec());
    let port = node_mut(&mut tree.root, &emmc.identity.wifi_port)
        .ok_or_else(|| Error::new(Code::Format, format!("the device tree has no {}", emmc.identity.wifi_port)))?;
    port.set("#address-cells", 1u32.to_be_bytes().to_vec());
    port.set("#size-cells", 0u32.to_be_bytes().to_vec());
    if !port.children.iter().any(|c| c.name == "wifi@1") {
        port.children.push(fdt::Node {
            name: "wifi@1".into(),
            properties: Vec::new(),
            children: Vec::new(),
        });
    }
    let node = port.children.iter_mut().find(|c| c.name == "wifi@1").expect("added");
    node.set("compatible", [emmc.identity.wifi_compatible.as_bytes(), b"\0"].concat());
    node.set("reg", 1u32.to_be_bytes().to_vec());
    node.set("local-mac-address", wifi.to_vec());
    Ok(tree.write())
}

/// A boot image for Amazon's LK: the zImage with the device tree appended,
/// the initramfs, the command line, behind the fake header. The tree's
/// /chosen names the command line and where LK puts the initramfs (the
/// header's ramdisk address) too: a kernel that takes no ATAGs into the
/// appended tree (no ARM_ATAG_DTB_COMPAT) still finds both.
pub fn boot_image(fake: &[u8], kernel: &[u8], tree: &[u8], initramfs: &[u8], cmdline: &str) -> Result<Vec<u8>> {
    if kernel.get(0x24..0x28) != Some(&0x016f_2818u32.to_le_bytes()[..]) {
        return Err(Error::new(Code::Format, "the kernel is no 32-bit ARM zImage"));
    }
    let mut parsed = fdt::Tree::read(tree).map_err(format)?;
    if !parsed.root.children.iter().any(|n| n.name == "chosen") {
        parsed.root.children.push(fdt::Node {
            name: "chosen".into(),
            properties: Vec::new(),
            children: Vec::new(),
        });
    }
    let chosen = parsed.root.children.iter_mut().find(|n| n.name == "chosen").expect("added");
    let start = android_boot::TANK.ramdisk;
    let end = u32::try_from(initramfs.len())
        .ok()
        .and_then(|n| start.checked_add(n))
        .ok_or_else(|| Error::new(Code::Format, "the initramfs is too large"))?;
    chosen.set("bootargs", [cmdline.as_bytes(), b"\0"].concat());
    chosen.set("linux,initrd-start", start.to_be_bytes().to_vec());
    chosen.set("linux,initrd-end", end.to_be_bytes().to_vec());
    let tree = parsed.write();
    let mut appended = kernel.to_vec();
    appended.resize(appended.len().next_multiple_of(4), 0);
    appended.extend_from_slice(&tree);
    let image = android_boot::build(&appended, initramfs, cmdline, android_boot::TANK).map_err(format)?;
    android_boot::behind_fake_header(fake, &image).map_err(format)
}

/// orchard-write's map from the release's root.map.json.
pub fn write_map(map: &[u8]) -> Result<String> {
    let map: Value = serde_json::from_slice(map).map_err(|_| Error::new(Code::Format, "the root map is not JSON"))?;
    if map["block_size"] != json!(4096) {
        return Err(Error::new(Code::Format, "the root map's blocks are not 4 KiB"));
    }
    let ranges = map["ranges"].as_array().ok_or_else(|| Error::new(Code::Format, "the root map has no ranges"))?;
    let mut out = String::new();
    let mut end = 0;
    for range in ranges {
        let (Some(start), Some(count)) = (range[0].as_u64(), range[1].as_u64()) else {
            return Err(Error::new(Code::Format, "a root map range is no pair of numbers"));
        };
        if start < end || count == 0 {
            return Err(Error::new(Code::Format, "the root map's ranges are out of order"));
        }
        end = start + count;
        out.push_str(&format!("{start} {count}\n"));
    }
    Ok(out)
}

/// The stick's folder on this computer: Orchard's own data, by the unit's
/// id (made from its ME_ID, which is never written down).
pub fn folder(unit: &str) -> PathBuf {
    crate::disk_file::folder().with_file_name("devices").join(unit)
}

/// For the add-on (chain::install_files): this computer's key, when the
/// install writes the board's whole eMMC from here.
pub fn add_on_keys(executor: &Executor, device: &Device) -> Result<Option<String>> {
    if executor.disk_file().is_some() {
        return Ok(None);
    }
    let board = Catalog::open(&executor.data()?)?.board(&device.board)?;
    match board.emmc() {
        Ok(_) => Ok(Some(std::fs::read_to_string(identity(executor.cache())?.with_extension("pub"))?)),
        Err(e) if e.code == Code::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether an install system started for `device`'s own storage lets this
/// computer in as root while it runs: only one whose add-on carried this
/// computer's key ([`add_on_keys`]), which is a board with eMMC data. Every
/// other install system has no authorized key and no password
/// (`install_env::add_on`), so nothing can be added to it.
pub fn lets_in(executor: &Executor, device: &Device) -> Result<bool> {
    let board = Catalog::open(&executor.data()?)?.board(&device.board)?;
    match board.emmc() {
        Ok(_) => Ok(true),
        Err(e) if e.code == Code::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn identity(cache: &Path) -> Result<PathBuf> {
    Ok(crate::ssh_keys::directory(cache)?.join("id_ed25519"))
}

/// Why nothing is installed on a stick whose eMMC Linux doesn't see.
pub const NO_EMMC: &str = "The stick's storage doesn't answer: Linux finds no eMMC on it.";

/// Why nothing is installed while the board data knows no Amazon update
/// whose LK the LK payload is for (`chain` in emmc.toml).
pub const NO_AMAZON_UPDATE: &str = "No known Amazon update matches this Fire TV Stick yet.";

/// Amazon's old LK and TZ (and the preloader, where the data names one)
/// from the first update of the data whose members have the SHA-256s it
/// names; the cache keeps them by hash. With no such update known, nothing
/// is installed.
pub fn amazon_chain(store: &Store, chain: &[Chain]) -> Result<(Vec<u8>, Vec<u8>, Option<Vec<u8>>)> {
    let Some(update) = chain.first() else {
        return Err(refused(NO_AMAZON_UPDATE));
    };
    let member = |name: &str, sha: &str| -> Result<Vec<u8>> {
        let key = Key::Sha256(sha.to_ascii_lowercase());
        if let Some(data) = store.get(&key)? {
            return Ok(data);
        }
        let mut archive = Archive::open(Http::new(&update.url, update.size, Duration::from_secs(60))?)?;
        let data = archive.read(name, 16 << 20).context(&update.url)?;
        if sha256(&data) != sha.to_ascii_lowercase() {
            return Err(Error::new(Code::Format, format!("{name} in Amazon's update is not the one the board data names")).context(&update.url));
        }
        store.put(&key, &data)?;
        Ok(data)
    };
    let preloader = match (&update.preloader, &update.preloader_sha256) {
        (Some(name), Some(sha)) => {
            let data = member(name, sha)?;
            // A boot0 image starts with its EMMC_BOOT header (amonet's and Amazon's alike).
            if !data.starts_with(b"EMMC_BOOT") {
                return Err(Error::new(Code::Format, format!("{name} in Amazon's update is no boot0 preloader")).context(&update.url));
            }
            Some(data)
        }
        (None, None) => None,
        _ => return Err(Error::new(Code::Format, "the board data names a preloader without its SHA-256, or the other way round").context(&update.url)),
    };
    Ok((member(&update.lk, &update.lk_sha256)?, member(&update.tz, &update.tz_sha256)?, preloader))
}

/// The stick over its USB network: `ssh` as root to the install system.
pub struct Ssh {
    argv: Vec<OsString>,
    /// The known hosts of this one start (its host key is made at boot),
    /// removed with the connection.
    hosts: PathBuf,
}

impl Drop for Ssh {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.hosts);
    }
}

/// Shell words quoted.
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

impl Ssh {
    /// Connects, waiting up to 60 s for the install system's SSH.
    pub fn connect(cache: &Path, board: &str) -> Result<Ssh> {
        Ssh::connect_within(cache, board, Duration::from_secs(60))
    }

    /// Connects, waiting up to `limit` for the install system's SSH.
    pub fn connect_within(cache: &Path, board: &str, limit: Duration) -> Result<Ssh> {
        // The cable is the trust: a fresh install system makes its key at
        // boot, learned here once for this start.
        let hosts = identity(cache)?.with_file_name(format!("known_hosts-emmc-{}", std::process::id()));
        let _ = std::fs::remove_file(&hosts);
        // Through the stick's own USB interface: the address alone is every
        // Orchard device's (crates/usb/src/network.rs), and another one on
        // the cable would answer in its place.
        let argv = orchard_remote::ssh::payload(&identity(cache)?, &hosts, orchard_remote::ssh::HOST, false);
        let argv = orchard_remote::through_board(argv, board)?;
        let ssh = Ssh { argv, hosts };
        orchard_remote::ssh::wait(&ssh.argv, &|| Ok(()), limit)?;
        Ok(ssh)
    }

    /// Runs `command` with `input` on standard input; its output, or the
    /// error it printed.
    fn run(&self, command: &str, input: Box<dyn Read + Send>, limit: Duration) -> Result<Vec<u8>> {
        self.run_watched(command, input, limit, &mut |_| {}, &mut |_| {})
    }

    /// [`Ssh::run`], telling `fed` how many bytes of `input` went out so
    /// far and `line` each line of output as it comes.
    fn run_watched(
        &self,
        command: &str,
        input: Box<dyn Read + Send>,
        limit: Duration,
        fed: &mut dyn FnMut(u64),
        line: &mut dyn FnMut(&str),
    ) -> Result<Vec<u8>> {
        let mut child = Command::new(&self.argv[0])
            .args(&self.argv[1..])
            .arg(format!("export PATH=/install:/bin:/sbin:/usr/bin:/usr/sbin; {command}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("ssh")?;
        let mut stdin = child.stdin.take().expect("piped");
        // Streamed: the root image is gigabytes.
        let count = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut counted = Counted { inner: input, count: count.clone() };
        let feeder = std::thread::spawn(move || std::io::copy(&mut counted, &mut stdin));
        let deadline = std::time::Instant::now() + limit;
        let mut stdout = child.stdout.take().expect("piped");
        let (chunks, arrived) = std::sync::mpsc::channel::<Vec<u8>>();
        let reader = std::thread::spawn(move || -> std::io::Result<()> {
            let mut buffer = vec![0u8; 64 << 10];
            loop {
                let n = stdout.read(&mut buffer)?;
                if n == 0 || chunks.send(buffer[..n].to_vec()).is_err() {
                    return Ok(());
                }
            }
        });
        let mut stderr = child.stderr.take().expect("piped");
        let errors = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        let (mut out, mut seen, mut told) = (Vec::new(), 0usize, 0u64);
        let mut take = |out: &mut Vec<u8>, seen: &mut usize, chunk: Vec<u8>| {
            out.extend_from_slice(&chunk);
            while let Some(end) = out[*seen..].iter().position(|&b| b == b'\n') {
                line(&String::from_utf8_lossy(&out[*seen..*seen + end]));
                *seen += end + 1;
            }
        };
        loop {
            while let Ok(chunk) = arrived.try_recv() {
                take(&mut out, &mut seen, chunk);
            }
            let now = count.load(std::sync::atomic::Ordering::Relaxed);
            if now != told {
                told = now;
                fed(now);
            }
            if let Some(status) = child.try_wait()? {
                let _ = feeder.join();
                reader.join().expect("reader")?;
                for chunk in arrived.try_iter() {
                    take(&mut out, &mut seen, chunk);
                }
                let err = errors.join().unwrap_or_default();
                if !status.success() {
                    // A program that reports in JSON lines (install_device.py) gives
                    // its reason on standard output: the last error it printed.
                    let printed = String::from_utf8_lossy(&out).into_owned();
                    let reason = printed
                        .lines()
                        .rev()
                        // install_device.py: emit('error', code=…, detail=…).
                        .find_map(|l| serde_json::from_str::<Value>(l).ok().filter(|e| e["event"] == "error").map(|e| format!("{} ({})", e["detail"].as_str().unwrap_or(""), e["code"].as_str().unwrap_or(""))))
                        .unwrap_or_else(|| err.trim().to_owned());
                    return Err(Error::new(Code::Io, format!("on the stick: {reason}")).context(command.split_whitespace().next().unwrap_or("")));
                }
                return Ok(out);
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                return Err(Error::new(Code::Timeout, "the stick took too long").context(command.to_owned()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn text(&self, command: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(command, Box::new(std::io::empty()), Duration::from_secs(30))?).into_owned())
    }

    fn sha_of(&self, area: Area, offset: u64, bytes: u64) -> Result<String> {
        let out = self.text(&format!(
            "dd if={} bs=512 skip={} count={} 2>/dev/null | sha256sum",
            area.node(),
            offset / SECTOR,
            bytes / SECTOR
        ))?;
        Ok(out.split_whitespace().next().unwrap_or("").to_owned())
    }
}

/// A reader that counts what was read from it.
struct Counted {
    inner: Box<dyn Read + Send>,
    count: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buffer)?;
        self.count.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

fn whole(offset: u64, bytes: u64) -> Result<()> {
    match offset % SECTOR == 0 && bytes % SECTOR == 0 {
        true => Ok(()),
        false => Err(Error::new(Code::InvalidInput, "eMMC access in whole sectors only")),
    }
}

/// A limit that grows with the bytes moved: at least 30 s, 1 s per MiB more.
fn limit_for(bytes: u64) -> Duration {
    Duration::from_secs(30 + (bytes >> 20))
}

impl Stick for Ssh {
    fn read(&mut self, area: Area, offset: u64, bytes: u64) -> Result<Vec<u8>> {
        whole(offset, bytes)?;
        let out = self.run(
            // No node: Linux found no eMMC (a stick whose storage doesn't
            // answer); said so, as dd's own words go with its counts to /dev/null.
            &format!(
                "[ -b {node} ] || {{ echo \"{NO_EMMC}\" >&2; exit 1; }}; dd if={node} bs=512 skip={} count={} 2>/dev/null",
                offset / SECTOR,
                bytes / SECTOR,
                node = area.node()
            ),
            Box::new(std::io::empty()),
            limit_for(bytes),
        )
        .map_err(|e| if e.to_string().contains(NO_EMMC) { refused(NO_EMMC) } else { e })?;
        match out.len() as u64 == bytes {
            true => Ok(out),
            false => Err(Error::new(Code::Io, format!("{} bytes of {} came back of {bytes}", out.len(), area.node()))),
        }
    }

    fn write(&mut self, area: Area, offset: u64, data: &[u8]) -> Result<()> {
        whole(offset, data.len() as u64)?;
        let unlock = match area {
            Area::User => String::new(),
            _ => format!("echo 0 > /sys/block/{}/force_ro && ", area.node().trim_start_matches("/dev/")),
        };
        let command = format!("{unlock}dd of={} bs=512 seek={} conv=notrunc,fsync 2>/dev/null", area.node(), offset / SECTOR);
        self.run(&command, Box::new(std::io::Cursor::new(data.to_vec())), limit_for(data.len() as u64))?;
        if self.sha_of(area, offset, data.len() as u64)? != sha256(data) {
            return Err(Error::new(Code::Io, format!("{} reads back differently at {offset:#x}", area.node())));
        }
        Ok(())
    }

    fn size(&mut self, area: Area) -> Result<u64> {
        let name = area.node().trim_start_matches("/dev/");
        let text = self.text(&format!("cat /sys/block/{name}/size"))?;
        text.trim()
            .parse::<u64>()
            .map(|s| s * SECTOR)
            .map_err(|_| Error::new(Code::Format, format!("{name}'s size reads {text:?}")))
    }

    fn cid(&mut self) -> Result<[u8; 16]> {
        rpmb::cid(&self.text("cat /sys/block/mmcblk0/device/cid")?).map_err(format)
    }

    fn mmio(&mut self, window: &Window, script: &str) -> Result<String> {
        let out = self.run(
            &format!("orchard-emmc mmio {:#x} {:#x}", window.base, window.size),
            Box::new(std::io::Cursor::new(script.as_bytes().to_vec())),
            Duration::from_secs(30),
        )?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn rpmb(&mut self, frames: &[u8], read: Option<u32>) -> Result<Vec<u8>> {
        let what = match read {
            Some(count) => format!("read {count}"),
            None => "write".to_owned(),
        };
        self.run(
            &format!("orchard-emmc rpmb /dev/mmcblk0rpmb {what}"),
            Box::new(std::io::Cursor::new(frames.to_vec())),
            Duration::from_secs(30),
        )
    }

    fn root(&mut self, job: &RootJob, progress: &mut dyn FnMut(Progress)) -> Result<()> {
        let run = "/run/orchard";
        self.run(
            &format!("mkdir -p {run} && cat > {run}/root.map"),
            Box::new(std::io::Cursor::new(job.map.clone().into_bytes())),
            Duration::from_secs(30),
        )?;
        let plan = serde_json::to_vec(&job.plan).expect("JSON");
        self.run(
            &format!("umask 077 && cat > {run}/plan.json"),
            Box::new(std::io::Cursor::new(plan)),
            Duration::from_secs(30),
        )?;
        for (name, data) in &job.files {
            self.run(
                &format!("umask 077 && cat > {run}/{}", quote(name)),
                Box::new(std::io::Cursor::new(data.to_vec())),
                limit_for(data.len() as u64),
            )?;
        }
        let image = std::fs::File::open(&job.image).context(job.image.display())?;
        let write = format!(
            "orchard-write {} {run}/root.map {} {}",
            quote(&job.node),
            job.image_bytes,
            quote(&job.image_sha256)
        );
        // A few MiB/s over USB and eMMC: up to an hour for the root.
        let bytes = job.image_bytes.max(1);
        let mut last = 0;
        self.run_watched(
            &write,
            Box::new(image),
            Duration::from_secs(3600),
            &mut |fed| {
                let percent = (fed.min(bytes) * 100 / bytes) as u8;
                if percent != last {
                    last = percent;
                    progress(Progress::Writing(percent));
                }
            },
            &mut |_| {},
        )?;
        progress(Progress::Written);
        let (fs_uuid, label) = (
            job.plan["root"]["fs_uuid"].as_str().unwrap_or(""),
            job.plan["root"]["label"].as_str().unwrap_or("linux"),
        );
        let node = quote(&job.node);
        // As the receiver finishes (orchard-install-usb.c, finish_worker): the
        // root's identity and size, its mounts, the finishing program inside it.
        let finish = format!(
            "set -e; tune2fs -U {fs} -L {label} {node}; resize2fs {node}; \
             mkdir -p /newroot; mount -t ext4 {node} /newroot; mount -t proc proc /newroot/proc; \
             mount -t sysfs sysfs /newroot/sys; mount -t devtmpfs dev /newroot/dev; \
             mount -t tmpfs -o mode=0755 tmpfs /newroot/run; mkdir -p /newroot/run/orchard /newroot/boot; \
             mount --bind {run} /newroot/run/orchard; cp /install/install_device.py /install/boot-entries {run}/; \
             mkdir -p /newroot/etc/orchard; cp {run}/{BOOT_CONFIG} /newroot/etc/orchard/{BOOT_CONFIG}; \
             status=0; chroot /newroot python3 /run/orchard/install_device.py finish /run/orchard/plan.json || status=$?; \
             rm -f {run}/secrets.json; sync; for point in run/orchard run dev sys proc ''; do umount /newroot/$point; done; sync; exit $status",
            fs = quote(fs_uuid),
            label = quote(label),
        );
        // Its events as they come: each step done is a step of 12.1's Finishing up.
        let out = self.run_watched(&finish, Box::new(std::io::empty()), Duration::from_secs(1800), &mut |_| {}, &mut |line| {
            if let Ok(event) = serde_json::from_str::<Value>(line) {
                if let (Some("step"), Some(step), Some("done")) = (event["event"].as_str(), event["step"].as_str(), event["state"].as_str()) {
                    progress(Progress::Step(step.to_owned()));
                }
            }
        })?;
        let events = String::from_utf8_lossy(&out).into_owned();
        if !events.lines().any(|l| serde_json::from_str::<Value>(l).is_ok_and(|e| e["event"] == "finished")) {
            let last = events.lines().rev().find(|l| l.contains("\"error\"")).unwrap_or("it stopped without finishing");
            return Err(Error::new(Code::Io, format!("the finishing program: {last}")));
        }
        Ok(())
    }

    fn restart(&mut self) -> Result<()> {
        // The connection goes with the stick: no answer is expected.
        let _ = self.run(
            "sync; (sleep 1; reboot -f) > /dev/null 2>&1 &",
            Box::new(std::io::empty()),
            Duration::from_secs(10),
        );
        Ok(())
    }
}

/// The finishing program's plan for a root in an existing partition: no
/// boot partition (the entry stays in the root's /boot; the boot image is
/// written from the same files), every partition of the table kept.
pub fn finish_plan(
    table: &gpt::Table,
    root: &gpt::Partition,
    entry: Value,
    layer: Value,
    firmware: Option<Value>,
    account: Option<Value>,
    image: Value,
) -> Value {
    let label: String = entry.get("id").and_then(Value::as_str).unwrap_or("linux").chars().take(16).collect();
    json!({
        "version": 2,
        "disk": {"path": "/dev/mmcblk0", "sector": SECTOR, "table": "kept"},
        "remove": null,
        "boot": null,
        "root": {"create": false, "number": root.number, "start": root.first, "blocks": root.blocks(),
                 "partuuid": gpt::guid_text(&root.guid), "fs_uuid": crate::install::uuid4(), "fs": "ext4", "label": label},
        "image": image,
        "layer": layer,
        "entry": entry,
        "firmware": firmware,
        "account": account,
        "present": table.partitions.iter().map(|p| gpt::guid_text(&p.guid)).collect::<Vec<_>>(),
    })
}

/// Whether the install of `device` writes its whole eMMC from here (a
/// board whose system takes the whole device and whose data has
/// `emmc.toml`, not into a disk file): then [`size`] and [`run`] stand in
/// for the receiver's inspect, plan and stream.
pub fn applies(executor: &Executor, device: &Device) -> Result<bool> {
    if !device.whole_device {
        return Ok(false);
    }
    Ok(add_on_keys(executor, device)?.is_some())
}

/// The size of the stick's eMMC user area, for 11.8f: step 1, the check
/// that it is a stick this install knows ([`check`]), over its USB
/// network. Nothing is written.
pub fn size(executor: &Executor, device: &Device) -> Result<u64> {
    let emmc = Catalog::open(&executor.data()?)?.board(&device.board)?.emmc()?;
    let mut stick = Ssh::connect(executor.cache(), &device.board)?;
    Ok(check(&mut stick, &emmc)?.emmc_bytes)
}

/// On an install system that is running already without the disk
/// program's interface (started for an install onto the stick's own eMMC,
/// whose add-on has neither `orchard-disk-usb` nor `install/disk`): what
/// its boot does for an install into a disk file (orchard
/// boot/initramfs/install/run), done now. The program comes on standard
/// input; its FunctionFS instance is made and its descriptors written, then
/// `install/disk` (which the receiver's disk lookup and the end of the boot
/// go by). The gadget is bound already, so the new interface joins on a
/// rebind, by a script of its own: it unbinds the USB network this command
/// runs over, a second after this command has answered.
const ADD_DISK: &str = r#"set -e
g=/sys/kernel/config/usb_gadget/orchard-system
d=/dev/usb-ffs/disk
if [ -e /install/disk ] && [ -e "$g/configs/c.1/ffs.disk" ]; then cat > /dev/null; exit 0; fi
cat > /install/orchard-disk-usb.new
chmod 755 /install/orchard-disk-usb.new
mv /install/orchard-disk-usb.new /install/orchard-disk-usb
[ -d "$g/functions/ffs.disk" ] || mkdir "$g/functions/ffs.disk"
mkdir -p "$d"
grep -q " $d functionfs " /proc/mounts || mount -t functionfs disk "$d"
[ -e "$d/ep2" ] || setsid /install/orchard-disk-usb > /dev/kmsg 2>&1 < /dev/null &
n=0
while [ ! -e "$d/ep2" ] && [ $n -lt 50 ]; do sleep 0.1; n=$((n + 1)); done
[ -e "$d/ep2" ] || { echo "orchard-disk-usb did not start: $(dmesg | grep orchard-disk | tail -1)" >&2; exit 1; }
echo usb > /install/disk
echo "$(cut -d' ' -f1 /proc/uptime) disk program added" >> /run/orchard/timeline
setsid sh -c 'sleep 1; udc=$(cat "$0/UDC"); echo "" > "$0/UDC"; ln -s "$0/functions/ffs.disk" "$0/configs/c.1/ffs.disk"; echo "$udc" > "$0/UDC"' "$g" > /run/orchard/disk-rebind.log 2>&1 < /dev/null &
"#;

/// An install into a disk file on an install system that is running
/// already without the disk program's interface ([`ADD_DISK`]): over its
/// USB network, as root with this computer's key (the eMMC route's add-on
/// let it in). The stick then comes back on USB with the interface;
/// waiting for that is the caller's.
pub fn add_disk_interface(executor: &Executor, device: &Device) -> Result<()> {
    let release = executor.release_for(&device.board)?;
    let tools = std::fs::read(executor.download(release.install_tools()?)?)?;
    let program = install_env::tool(&tools, "orchard-disk-usb")?;
    let stick = Ssh::connect_within(executor.cache(), &device.board, Duration::from_secs(15))?;
    stick.run(ADD_DISK, Box::new(std::io::Cursor::new(program)), Duration::from_secs(60))?;
    Ok(())
}

/// Restarts an install system that is running already and can't serve
/// this install (it has another disk file): over its USB network, as root
/// with this computer's key. A stick whose eMMC doesn't start comes back in
/// the boot ROM's download mode by itself; one that starts from its eMMC
/// starts that, and goes into download mode only by its CLK and GND steps.
pub fn restart_install_system(executor: &Executor, device: &Device) -> Result<()> {
    let stick = Ssh::connect_within(executor.cache(), &device.board, Duration::from_secs(15))?;
    // After this command has answered: the restart takes the network with it.
    stick.run("setsid sh -c 'sleep 1; sync; reboot -f' > /dev/null 2>&1 < /dev/null &", Box::new(std::io::empty()), Duration::from_secs(30))?;
    Ok(())
}

/// Where the root keeps what its boot image is made with (read by
/// orchard's /usr/lib/orchard/android-boot on every kernel change): in
/// the root's /etc/orchard.
pub const BOOT_CONFIG: &str = "android-boot";
/// The layer's program that makes the boot image again from the newest
/// kernel's boot entry and writes it to `boot` (orchard
/// boot/initramfs/install/android-boot).
const BOOT_PROGRAM: &str = "usr/lib/orchard/android-boot";

/// /etc/orchard/android-boot: the `boot` partition, the image's layout,
/// and the stick's addresses with where they go in the device tree. Its
/// addresses stay on the stick: every kernel change writes them again
/// from here, nothing on a computer holds them.
pub fn boot_config(partition: &str, emmc: &Emmc, bluetooth: [u8; 6], wifi: [u8; 6]) -> Result<String> {
    let hex = |a: [u8; 6]| a.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let l = android_boot::TANK;
    let fields = [
        ("partition", partition.to_owned()),
        ("partition_name", "boot".to_owned()),
        ("page", l.page.to_string()),
        ("kernel", format!("{:#x}", l.kernel)),
        ("ramdisk", format!("{:#x}", l.ramdisk)),
        ("second", format!("{:#x}", l.second)),
        ("tags", format!("{:#x}", l.tags)),
        ("bluetooth_node", emmc.identity.bluetooth.clone()),
        ("bluetooth_address", hex(bluetooth)),
        ("wifi_port", emmc.identity.wifi_port.clone()),
        ("wifi_compatible", emmc.identity.wifi_compatible.clone()),
        ("wifi_address", hex(wifi)),
    ];
    if let Some((key, _)) = fields.iter().find(|(_, v)| v.is_empty() || v.contains(['\n', '\r'])) {
        return Err(Error::new(Code::Format, format!("the boot image's {key} is empty or spans lines")));
    }
    let mut text = "# The stick's boot image: read by /usr/lib/orchard/android-boot on every kernel change.\n".to_owned();
    for (key, value) in fields {
        text.push_str(&format!("{key}={value}\n"));
    }
    Ok(text)
}

/// The flow's entry: with the install system of `device` (a board with
/// `emmc.toml`) up on USB, the whole install of the release onto its eMMC.
/// `account` makes the plan's account from the release, once the stick is
/// checked and backed up (None: the release's own); `secrets` is its
/// secrets.json, as the receiver's install takes them. `progress` hears
/// each step ([`flow_event`] makes 12.1's of them). Ends with the stick
/// restarting from its eMMC.
pub fn run(
    executor: &Executor,
    device: &Device,
    account: &mut dyn FnMut(&crate::release::Release) -> Result<Option<Value>>,
    secrets: Option<Vec<u8>>,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(&device.board)?;
    let emmc = board.emmc()?;
    let store = Store::open(Some(executor.cache()))?;
    // 12.1 shows the backup from the start: it is the first thing done to the stick.
    progress(Progress::Backup(0));
    // What can be refused without the stick, first.
    say(progress, "Getting Amazon's TZ and LK from Amazon's update");
    let (lk, tz, preloader) = amazon_chain(&store, &emmc.chain)?;
    let release = executor.release_for(&device.board)?;
    let platform = release
        .platform_for(&device.board)
        .ok_or_else(|| refused(format!("{} does not cover this board yet", release.name)))?
        .clone();
    executor.check_install_tools(&device.board)?;
    let tools = std::fs::read(executor.download(release.install_tools()?)?)?;
    let (lk_payload, fake) = tank_pieces(&tools)?;
    let layer = std::fs::read(executor.download(&platform.layer)?)?;
    // Behind Amazon's TZ: the installed boot's own device tree.
    let devicetree = format!("{}.dtb", emmc.boot.dtb);
    let files = install_env::boot_files(&layer, &devicetree)?;
    if !install_env::layer_has(&layer, BOOT_PROGRAM)? {
        return Err(refused(format!(
            "{} {} can't make the stick's boot image again when its kernel changes (its platform layer lacks {BOOT_PROGRAM}): a newer release can",
            release.name, release.version
        )));
    }

    say(progress, "Connecting to the stick over its USB network");
    let mut stick = Ssh::connect(executor.cache(), &device.board)?;
    say(progress, "Checking the stick");
    let survey = check(&mut stick, &emmc)?;
    let root = survey.partition(&emmc.root.partition)?.clone();
    // One folder per backup, by its time (seconds since 1970): a later install keeps the earlier ones.
    let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let folder = folder(&device.id.0).join(format!("backup-{when}"));
    say(progress, "Backing up the stick to this computer");
    backup(&mut stick, &survey, &folder, progress)?;
    let preloader_head = std::fs::read(folder.join("boot0.bin"))?
        .get(..PRELOADER_HEAD as usize)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::new(Code::Io, "the backup's boot0 is short"))?;

    let (bluetooth, wifi) = addresses(&survey.idme, &device.id.0);
    let tree = with_addresses(&files.tree, &emmc, bluetooth, wifi)?;
    let entry = orchard_boards::install_plan::entry(&release.name, release.cmdline.as_deref(), &devicetree);
    let partuuid = gpt::guid_text(&root.guid);
    let options = entry["options"].as_str().unwrap_or("");
    let boot = boot_image(&fake, &files.kernel, &tree, &files.initrd, &format!("root=PARTUUID={partuuid} rw {options}"))?;
    let add_on = install_env::add_on(
        &tools,
        &install_env::Device {
            ecid: u64::from_str_radix(&device.id.0, 16).unwrap_or(0),
            disk_file: false,
            whole_emmc: add_on_keys(executor, device)?,
        },
    )?;
    let (initramfs, bootargs) = install_env::install_parts(&files, &add_on);
    let recovery = boot_image(&fake, &files.kernel, &tree, &initramfs, &bootargs)?;

    let firmware_dir = executor.firmware_for(&device.board)?;
    let firmware = crate::install::firmware_files_of(&firmware_dir)?;
    let mixin = install_env::firmware_mixin(&device.board, &firmware)?;
    let map = std::fs::read(executor.download(&release.root_map)?)?;
    let image_path = executor.download(&release.root)?;
    let boot_part = survey.partition("boot")?.number;
    let config = boot_config(&format!("mmcblk0p{boot_part}"), &emmc, bluetooth, wifi)?;
    let mut job_files = vec![
        ("platform.tar.gz".to_owned(), layer.clone()),
        ("firmware.tar.gz".to_owned(), mixin.clone()),
        (BOOT_CONFIG.to_owned(), config.into_bytes()),
    ];
    if let Some(secrets) = secrets {
        job_files.push(("secrets.json".to_owned(), secrets));
    }
    // The root's own kernel package, as any install's: the system then owns
    // its kernel through its package manager and gets kernel updates.
    let kernel = match executor.kernel_package(&device.board)? {
        Some((pkg, path)) => {
            job_files.push((pkg.file.clone(), std::fs::read(path)?));
            Some(pkg)
        }
        None => None,
    };
    let image = json!({"bytes": release.root.bytes, "sha256": release.root.sha256, "expanded_bytes": release.root.expanded_bytes,
                       "map": serde_json::from_slice::<Value>(&map).map_err(|_| Error::new(Code::Format, "the root map is not JSON"))?});
    let layer_json = json!({"path": "/run/orchard/platform.tar.gz", "bytes": platform.layer.bytes, "sha256": platform.layer.sha256, "expanded_bytes": platform.layer.expanded_bytes});
    let firmware_json = json!({"path": "/run/orchard/firmware.tar.gz", "bytes": mixin.len(), "sha256": sha256(&mixin)});
    let mut plan = finish_plan(
        &survey.table,
        &root,
        entry,
        layer_json,
        Some(firmware_json),
        account(&release)?.or_else(|| release.account.clone()),
        image,
    );
    // This computer's time zone, as any install's plan has it.
    if let Some(zone) = crate::timezone::here() {
        plan["timezone"] = json!(zone);
    }
    if let Some(pkg) = &kernel {
        plan["kernel_package"] = crate::install::kernel_package_plan(pkg);
    }
    let job = RootJob {
        node: format!("/dev/mmcblk0p{}", root.number),
        image: image_path,
        image_bytes: release.root.bytes,
        image_sha256: release.root.sha256.clone(),
        map: write_map(&map)?,
        plan,
        files: job_files,
    };
    let pieces = Pieces {
        preloader_head,
        lk_payload,
        lk,
        tz,
        preloader,
        boot,
        recovery,
    };
    install(&mut stick, &emmc, &survey, &pieces, &job, progress)
}

/// The LK payload and the fake header from the release's install tools
/// (orchard's boot/mediatek/tank, in install-tools-armv7.tar.gz).
pub fn tank_pieces(install_tools: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(install_tools)
        .take(256 << 20)
        .read_to_end(&mut tar)
        .map_err(|e| Error::new(Code::Format, format!("install-tools.tar.gz: {e}")))?;
    let archive = orchard_formats::tar::read(&tar).map_err(format)?;
    let find = |name: &str| {
        archive
            .files
            .iter()
            .find(|f| f.path.trim_start_matches("./") == name)
            .map(|f| f.data.to_vec())
            .ok_or_else(|| {
                Error::new(
                    Code::NotFound,
                    format!("the install tools lack {name}: installing onto the Fire TV Stick's eMMC needs a newer orchard"),
                )
            })
    };
    let (payload, fake) = (find("tank-lk-payload.bin")?, find("tank-microloader.bin")?);
    if fake.len() != android_boot::FAKE {
        return Err(Error::new(Code::Format, "tank-microloader.bin is not the 1 KiB fake header"));
    }
    Ok((payload, fake))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;

    const KEY: [u8; 32] = [0x5a; 32];

    #[test]
    fn the_disk_interface_is_added_as_the_boot_adds_it() {
        // A shell's own check of the script, as busybox sh reads it.
        let parsed = Command::new("sh").arg("-n").arg("-c").arg(ADD_DISK).output().unwrap();
        assert!(parsed.status.success(), "{}", String::from_utf8_lossy(&parsed.stderr));
        // The names orchard's install boot gives them (boot/initramfs/install/run):
        // the receiver and the end of the boot go by install/disk.
        for word in ["/sys/kernel/config/usb_gadget/orchard-system", "functions/ffs.disk", "mount -t functionfs disk", "/install/orchard-disk-usb", "echo usb > /install/disk", "configs/c.1/ffs.disk"] {
            assert!(ADD_DISK.contains(word), "{word}");
        }
        // The marker only once the program's endpoints are there, and the
        // rebind after this command has answered, detached from it.
        let (ready, marker, rebind) = (ADD_DISK.find("ep2\" ] || {").unwrap(), ADD_DISK.find("echo usb").unwrap(), ADD_DISK.find("setsid sh -c 'sleep 1;").unwrap());
        assert!(ready < marker && marker < rebind);
    }

    fn emmc() -> Emmc {
        toml::from_str(
            r#"schema = 1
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
"#,
        )
        .unwrap()
    }

    /// A stick in memory: areas, an RPMB block with a counter, and a log
    /// of what was done, in order.
    struct Fake {
        areas: BTreeMap<&'static str, Vec<u8>>,
        rpmb: [u8; 256],
        counter: u32,
        log: Vec<String>,
        /// The key the eMMC knows, and the one the SoC's engine makes.
        key: [u8; 32],
        made: [u8; 32],
        fail_root: bool,
    }

    fn name(area: Area) -> &'static str {
        match area {
            Area::User => "user",
            Area::Boot0 => "boot0",
            Area::Boot1 => "boot1",
        }
    }

    /// A table the shape of tank's (sizes scaled down), MiB units.
    const PARTS: [(&str, u64, u64); 7] = [
        ("UBOOT", 1, 1),
        ("boot", 2, 2),
        ("recovery", 4, 2),
        ("MISC", 6, 1),
        ("TEE1", 7, 1),
        ("TEE2", 8, 1),
        ("userdata", 9, 4),
    ];

    impl Fake {
        fn new() -> Fake {
            let parts: Vec<(&str, u64, u64)> = PARTS.iter().map(|(n, s, l)| (*n, s * 2048, l * 2048)).collect();
            let user = gpt_disk(14 * 2048, &parts);
            let mut boot0 = b"EMMC_BOOT".to_vec();
            boot0.resize(4 << 20, 0x77);
            let boot1 = orchard_formats_idme_sample();
            Fake {
                areas: BTreeMap::from([("user", user), ("boot0", boot0), ("boot1", boot1)]),
                rpmb: *b"AMZN"
                    .iter()
                    .chain([1u8; 252].iter())
                    .copied()
                    .collect::<Vec<u8>>()
                    .first_chunk::<256>()
                    .unwrap(),
                counter: 7,
                log: Vec::new(),
                key: KEY,
                made: KEY,
                fail_root: false,
            }
        }

        fn signed(&self, mut frame: rpmb::Frame) -> Vec<u8> {
            let bytes = frame.bytes();
            frame.mac = rpmb::mac(&self.key, &bytes);
            frame.bytes().to_vec()
        }
    }

    /// A disk of `total` sectors with a GPT of `parts` (name, first, blocks), both copies.
    fn gpt_disk(total: u64, parts: &[(&str, u64, u64)]) -> Vec<u8> {
        let mut disk = vec![0u8; (total * 512) as usize];
        for (at, data) in gpt::empty(512, total, [9; 16]).unwrap() {
            disk[at as usize..at as usize + data.len()].copy_from_slice(&data);
        }
        let table = |header: u64| {
            let h = disk[(header * 512) as usize..(header * 512 + 512) as usize].to_vec();
            let (lba, count) = gpt::entries_of(&h).unwrap();
            gpt::parse(&h, &disk[(lba * 512) as usize..(lba * 512) as usize + count as usize * 128]).unwrap()
        };
        let (primary, backup) = (table(1), table(total - 1));
        let add: Vec<gpt::New> = parts
            .iter()
            .enumerate()
            .map(|(i, (name, first, blocks))| gpt::New {
                kind: [1; 16],
                guid: [i as u8 + 1; 16],
                first: *first,
                blocks: *blocks,
                name: (*name).to_owned(),
            })
            .collect();
        let changed = gpt::change(&primary, &backup, &[], &add).unwrap();
        let mut put = |at: u64, data: &[u8]| disk[(at * 512) as usize..(at * 512) as usize + data.len()].copy_from_slice(data);
        put(1, &changed.primary_header);
        put(2, &changed.entries);
        put(backup.entries_lba, &changed.entries);
        put(total - 1, &changed.backup_header);
        disk
    }

    fn orchard_formats_idme_sample() -> Vec<u8> {
        let mut out = idme::MAGIC.to_vec();
        out.extend_from_slice(b"2.1\0");
        out.extend_from_slice(&1u32.to_le_bytes());
        let mut descriptor = b"bt_mac_addr".to_vec();
        descriptor.resize(16, 0);
        out.extend_from_slice(&descriptor);
        for word in [16u32, 1, 0x124] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(b"a0b1c2d3e4f5\0\0\0\0");
        out.resize(4 << 20, 0);
        out
    }

    impl Stick for Fake {
        fn read(&mut self, area: Area, offset: u64, bytes: u64) -> Result<Vec<u8>> {
            let data = &self.areas[name(area)];
            Ok(data[offset as usize..(offset + bytes) as usize].to_vec())
        }

        fn write(&mut self, area: Area, offset: u64, data: &[u8]) -> Result<()> {
            assert_eq!(offset % 512, 0);
            assert_eq!(data.len() % 512, 0);
            self.log.push(format!("write {} {offset:#x} {}", name(area), data.len()));
            let area = self.areas.get_mut(name(area)).unwrap();
            area[offset as usize..offset as usize + data.len()].copy_from_slice(data);
            Ok(())
        }

        fn size(&mut self, area: Area) -> Result<u64> {
            Ok(self.areas[name(area)].len() as u64)
        }

        fn cid(&mut self) -> Result<[u8; 16]> {
            Ok([0x15; 16])
        }

        fn mmio(&mut self, window: &Window, script: &str) -> Result<String> {
            assert_eq!(window.base, 0x1000_a000);
            assert_eq!(script.matches("\nr ").count(), 8);
            // What the engine made: the key, reversed (amonet's order).
            let mut made = self.made;
            made.reverse();
            Ok(made
                .chunks(4)
                .map(|w| format!("0x{:08x}\n", u32::from_le_bytes(w.try_into().unwrap())))
                .collect())
        }

        fn rpmb(&mut self, frames: &[u8], read: Option<u32>) -> Result<Vec<u8>> {
            let request = rpmb::Frame::parse(&frames[..512]).unwrap();
            match (read, request.kind) {
                (Some(1), rpmb::READ_COUNTER) => Ok(self.signed(rpmb::Frame {
                    nonce: request.nonce,
                    counter: self.counter,
                    kind: 0x0200,
                    ..request
                })),
                (Some(1), rpmb::READ_DATA) => Ok(self.signed(rpmb::Frame {
                    nonce: request.nonce,
                    data: self.rpmb,
                    counter: self.counter,
                    kind: 0x0400,
                    ..request
                })),
                (None, rpmb::WRITE_DATA) => {
                    assert_eq!(
                        rpmb::mac(&self.key, &frames[..512].try_into().unwrap()),
                        request.mac,
                        "signed with the stick's key"
                    );
                    assert_eq!(request.counter, self.counter);
                    self.rpmb = request.data;
                    self.counter += 1;
                    self.log.push("rpmb write".into());
                    Ok(self.signed(rpmb::Frame {
                        counter: self.counter,
                        kind: 0x0300,
                        ..request
                    }))
                }
                other => panic!("unexpected RPMB request {other:?}"),
            }
        }

        fn root(&mut self, job: &RootJob, progress: &mut dyn FnMut(Progress)) -> Result<()> {
            self.log.push(format!("root {}", job.node));
            progress(Progress::Writing(50));
            progress(Progress::Written);
            progress(Progress::Step("firmware".into()));
            match self.fail_root {
                true => Err(Error::new(Code::Io, "the finishing program failed")),
                false => Ok(()),
            }
        }

        fn restart(&mut self) -> Result<()> {
            self.log.push("restart".into());
            Ok(())
        }
    }

    fn fake_header() -> Vec<u8> {
        let mut fake = b"ANDROID!".to_vec();
        fake.resize(1024, 0xee);
        fake
    }

    fn pieces(stick: &mut Fake) -> Pieces {
        Pieces {
            preloader_head: stick.areas["boot0"][..4096].to_vec(),
            lk_payload: vec![0x11; 1000],
            lk: vec![0x22; 1000],
            tz: vec![0x33; 1000],
            preloader: None,
            boot: vec![0x44; 3000],
            recovery: vec![0x55; 3000],
        }
    }

    fn job() -> RootJob {
        RootJob {
            node: "/dev/mmcblk0p7".into(),
            image: PathBuf::new(),
            image_bytes: 0,
            image_sha256: String::new(),
            map: String::new(),
            plan: Value::Null,
            files: Vec::new(),
        }
    }

    #[test]
    fn the_check_takes_a_known_stick_and_its_rpmb_key() {
        let mut stick = Fake::new();
        let survey = check(&mut stick, &emmc()).unwrap();
        assert_eq!(survey.rpmb_key, KEY);
        assert_eq!(survey.emmc_bytes, 14 << 20);
        assert_eq!(survey.idme.address("bt_mac_addr"), Some([0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5]));
        assert!(stick.log.is_empty(), "nothing written: {:?}", stick.log);
    }

    #[test]
    fn the_check_refuses_anything_else_and_writes_nothing() {
        let cases: [(&str, fn(&mut Fake)); 4] = [
            ("GPT", |s| s.areas.get_mut("user").unwrap()[512] = 0),
            ("boot0", |s| s.areas.get_mut("boot0").unwrap()[0] = b'X'),
            ("boot1", |s| s.areas.get_mut("boot1").unwrap()[0] = b'X'),
            // The engine makes another key than the eMMC's: its answer doesn't authenticate.
            ("RPMB", |s| s.made = [0x01; 32]),
        ];
        for (what, spoil) in cases {
            let mut stick = Fake::new();
            spoil(&mut stick);
            let error = check(&mut stick, &emmc()).unwrap_err();
            assert!(error.to_string().contains(what), "{what}: {error}");
            assert!(stick.log.is_empty(), "{what}: {:?}", stick.log);
        }
    }

    #[test]
    fn a_stick_without_a_partition_the_data_names_is_refused() {
        let mut data = emmc();
        data.check.partitions.push("system".into());
        let error = check(&mut Fake::new(), &data).unwrap_err();
        assert!(error.to_string().contains("system"), "{error}");
    }

    /// With the update's preloader named (amonet writes the old one that
    /// goes with the old LK), boot0 ends up starting with it, written last;
    /// the stick's own head is not put back.
    #[test]
    fn the_updates_preloader_goes_to_boot0_last() {
        let mut stick = Fake::new();
        let survey = check(&mut stick, &emmc()).unwrap();
        let mut pieces = pieces(&mut stick);
        let mut preloader = b"EMMC_BOOT".to_vec();
        preloader.resize(110080, 0x66);
        pieces.preloader = Some(preloader.clone());
        install(&mut stick, &emmc(), &survey, &pieces, &job(), &mut |_| {}).unwrap();
        assert_eq!(&stick.areas["boot0"][..preloader.len()], &preloader[..]);
        let last_boot0 = stick.log.iter().rposition(|l| l.contains("boot0")).unwrap();
        let last_other = stick.log.iter().rposition(|l| !l.contains("boot0") && !l.contains("restart")).unwrap();
        assert!(last_boot0 > last_other, "{:?}", stick.log);
    }

    #[test]
    fn the_install_writes_in_amonets_order() {
        let mut stick = Fake::new();
        let survey = check(&mut stick, &emmc()).unwrap();
        let pieces = pieces(&mut stick);
        let mut said = Vec::new();
        install(&mut stick, &emmc(), &survey, &pieces, &job(), &mut |p| said.push(p)).unwrap();
        let mib = |n: u64| n << 20;
        assert_eq!(
            stick.log,
            [
                "write boot0 0x0 4096".to_owned(),
                "rpmb write".into(),
                format!("write boot0 0x80000 {}", 0x80000),
                format!("write user {:#x} 1024", mib(7)),
                format!("write user {:#x} 1024", mib(8)),
                format!("write user {:#x} 1024", mib(1)),
                format!("write user {:#x} 3072", mib(2)),
                format!("write user {:#x} 3072", mib(4)),
                "root /dev/mmcblk0p7".into(),
                format!("write user {:#x} {}", mib(6), mib(1)),
                "write boot0 0x0 4096".into(),
                "restart".into(),
            ]
        );
        assert_eq!(stick.rpmb, [0; 256]);
        assert_eq!(&stick.areas["boot0"][..4096], &pieces.preloader_head[..], "the preloader is back");
        assert_eq!(&stick.areas["boot0"][0x80000..0x80000 + 1000], &[0x11; 1000][..]);
        assert!(
            stick.areas["boot0"][0x80000 + 1000..0x100000].iter().all(|&b| b == 0),
            "the payload's region is zero behind it"
        );
        assert!(stick.areas["user"][mib(6) as usize..mib(7) as usize].iter().all(|&b| b == 0), "MISC cleared");
        assert_eq!(said.last().unwrap(), &Progress::Said("Restarting the stick".into()));
        // 12.1: the writing from before the first write, the image, then the finishing steps.
        let events: Vec<_> = said.iter().filter_map(flow_event).collect();
        assert_eq!(
            events,
            [
                orchard_flow::Event::InstallProgress(1),
                orchard_flow::Event::InstallProgress(50),
                orchard_flow::Event::Streamed,
                orchard_flow::Event::InstallStep("firmware".into()),
            ]
        );
        assert_eq!(said.iter().position(|p| p == &Progress::Writing(1)), Some(0), "nothing written before it says so");
    }

    #[test]
    fn a_failed_root_leaves_the_stick_in_download_mode() {
        let mut stick = Fake::new();
        stick.fail_root = true;
        let survey = check(&mut stick, &emmc()).unwrap();
        let pieces = pieces(&mut stick);
        assert!(install(&mut stick, &emmc(), &survey, &pieces, &job(), &mut |_| {}).is_err());
        assert!(
            stick.areas["boot0"][9..4096].iter().all(|&b| b == 0),
            "no preloader: the boot ROM waits in download mode"
        );
        assert!(!stick.log.contains(&"restart".to_owned()));
    }

    #[test]
    fn pieces_that_do_not_fit_are_refused_before_anything_is_written() {
        let mut stick = Fake::new();
        let survey = check(&mut stick, &emmc()).unwrap();
        let mut big = pieces(&mut stick);
        big.boot = vec![1; 3 << 20];
        let error = install(&mut stick, &emmc(), &survey, &big, &job(), &mut |_| {}).unwrap_err();
        assert!(error.to_string().contains("boot image"), "{error}");
        let mut other = pieces(&mut stick);
        other.preloader_head = vec![0; 4096];
        assert!(install(&mut stick, &emmc(), &survey, &other, &job(), &mut |_| {}).is_err());
        assert!(stick.log.is_empty(), "{:?}", stick.log);
    }

    #[test]
    fn the_backup_has_the_boot_areas_the_changed_partitions_and_rpmb() {
        let mut stick = Fake::new();
        let survey = check(&mut stick, &emmc()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut percents = Vec::new();
        let manifest = backup(&mut stick, &survey, dir.path(), &mut |p| {
            if let Progress::Backup(n) = p {
                percents.push(n);
            }
        })
        .unwrap();
        assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
        assert_eq!(percents.last(), Some(&100));
        let files = manifest["files"].as_object().unwrap();
        for name in [
            "gpt.bin",
            "gpt-backup.bin",
            "boot0.bin",
            "boot1.bin",
            "UBOOT.bin",
            "TEE1.bin",
            "TEE2.bin",
            "boot.bin",
            "recovery.bin",
            "MISC.bin",
            "rpmb-block0.bin",
        ] {
            assert!(files.contains_key(name), "{name}");
            assert_eq!(files[name]["sha256"], sha256(&std::fs::read(dir.path().join(name)).unwrap()));
        }
        assert_eq!(std::fs::read(dir.path().join("boot0.bin")).unwrap().len(), 4 << 20);
        assert_eq!(&std::fs::read(dir.path().join("rpmb-block0.bin")).unwrap()[..4], b"AMZN");
        assert_eq!(manifest["rpmb_counter"], 7);
        assert!(stick.log.is_empty(), "a backup writes nothing");
    }

    /// The board data's Amazon update, read from Amazon's server as the
    /// install reads it: LK, TZ and preloader by range from the 489 MB file,
    /// each checked by its SHA-256. Network and ORCHARD_TEST_DATA:
    /// `cargo test -p orchard-runtime -- --ignored amazon_chain_from_amazon`.
    #[test]
    #[ignore]
    fn amazon_chain_from_amazon() {
        let data = std::env::var("ORCHARD_TEST_DATA").expect("ORCHARD_TEST_DATA");
        let emmc = orchard_boards::catalog::Catalog::open(Path::new(&data)).unwrap().board("tank").unwrap().emmc().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path())).unwrap();
        // amazon_chain checks every member against the data's SHA-256.
        let (lk, tz, preloader) = amazon_chain(&store, &emmc.chain).unwrap();
        assert!(!lk.is_empty() && !tz.is_empty());
        assert!(preloader.unwrap().starts_with(b"EMMC_BOOT"));
    }

    #[test]
    fn without_a_known_amazon_update_nothing_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path())).unwrap();
        let error = amazon_chain(&store, &[]).unwrap_err();
        assert_eq!(error.code, Code::Unsupported);
        assert_eq!(error.message, NO_AMAZON_UPDATE);
    }

    #[test]
    fn addresses_come_from_idme_else_from_the_unit() {
        let idme = idme::parse(&orchard_formats_idme_sample()).unwrap();
        let (bt, wifi) = addresses(&idme, "8a1b2c3d4e5f");
        assert_eq!(bt, [0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5]);
        assert_eq!(wifi[0] & 0x03, 0x02, "no mac_addr: locally administered, unicast");
        assert_eq!(addresses(&idme, "8a1b2c3d4e5f").1, wifi, "stable");
        assert_ne!(addresses(&idme, "8a1b2c3d4e60").1, wifi, "per unit");
    }

    #[test]
    fn the_tree_gets_the_addresses_where_the_drivers_read_them() {
        let leaf = |name: &str| fdt::Node {
            name: name.into(),
            properties: Vec::new(),
            children: Vec::new(),
        };
        let mut serial = leaf("serial@11003000");
        serial.children.push(leaf("bluetooth"));
        let mut soc = leaf("soc");
        soc.children.extend([serial, leaf("usb@11270000")]);
        let mut root = leaf("");
        root.children.push(soc);
        let tree = fdt::Tree {
            root,
            reservations: Vec::new(),
            boot_cpu: 0,
        }
        .write();
        let out = fdt::Tree::read(&with_addresses(&tree, &emmc(), [1, 2, 3, 4, 5, 6], [0xa, 0xb, 0xc, 0xd, 0xe, 0xf]).unwrap()).unwrap();
        let soc = &out.root.children[0];
        let prop = |node: &fdt::Node, name: &str| node.properties.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(prop(&soc.children[0].children[0], "local-bd-address"), [6, 5, 4, 3, 2, 1], "little-endian");
        let wifi = &soc.children[1].children[0];
        assert_eq!(wifi.name, "wifi@1");
        assert_eq!(prop(wifi, "compatible"), b"usb a5c,bd27\0");
        assert_eq!(prop(wifi, "reg"), 1u32.to_be_bytes());
        assert_eq!(prop(wifi, "local-mac-address"), [0xa, 0xb, 0xc, 0xd, 0xe, 0xf]);
        let mut empty = leaf("");
        empty.children.push(leaf("soc"));
        let bare = fdt::Tree {
            root: empty,
            reservations: Vec::new(),
            boot_cpu: 0,
        }
        .write();
        assert!(with_addresses(&bare, &emmc(), [0; 6], [0; 6]).is_err());
    }

    #[test]
    fn the_boot_image_appends_the_tree_and_hides_behind_the_fake_header() {
        let mut kernel = vec![0u8; 0x40];
        kernel[0x24..0x28].copy_from_slice(&0x016f_2818u32.to_le_bytes());
        kernel.push(1);
        let tree = fdt::Tree {
            root: fdt::Node::default(),
            reservations: Vec::new(),
            boot_cpu: 0,
        }
        .write();
        let written = boot_image(&fake_header(), &kernel, &tree, b"INITRAMFS", "root=PARTUUID=x rw").unwrap();
        assert_eq!(&written[..1024], &fake_header()[..]);
        let image = android_boot::as_read(&written);
        let header = android_boot::parse(&image).unwrap();
        assert_eq!(header.layout.kernel, 0x8000_8000);
        assert_eq!(header.cmdline, "root=PARTUUID=x rw");
        assert_eq!(header.ramdisk_size, 9);
        // The zImage padded to 4 bytes, then the tree, whose /chosen has the command line and initramfs.
        let appended = &image[2048 + 0x44..2048 + header.kernel_size as usize];
        let chosen = fdt::Tree::read(appended)
            .unwrap()
            .root
            .children
            .into_iter()
            .find(|n| n.name == "chosen")
            .unwrap();
        let prop = |name: &str| chosen.properties.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(prop("bootargs"), b"root=PARTUUID=x rw\0");
        assert_eq!(prop("linux,initrd-start"), 0x8400_0000u32.to_be_bytes());
        assert_eq!(prop("linux,initrd-end"), (0x8400_0000u32 + 9).to_be_bytes());
        assert!(boot_image(&fake_header(), b"no zimage", &tree, b"I", "").is_err());
    }

    #[test]
    fn the_write_map_is_orchard_writes() {
        assert_eq!(
            write_map(br#"{"format":1,"block_size":4096,"ranges":[[0,10],[32,2]]}"#).unwrap(),
            "0 10\n32 2\n"
        );
        assert!(write_map(br#"{"block_size":512,"ranges":[]}"#).is_err());
        assert!(write_map(br#"{"block_size":4096,"ranges":[[10,1],[5,1]]}"#).is_err());
    }

    #[test]
    fn the_finish_plan_keeps_the_table_and_takes_userdata() {
        let mut stick = Fake::new();
        let survey = check(&mut stick, &emmc()).unwrap();
        let root = survey.partition("userdata").unwrap();
        let entry = orchard_boards::install_plan::entry("Omarchy A", None, "mt8127-amazon-tank.dtb");
        let plan = finish_plan(&survey.table, root, entry, json!({}), None, None, json!({}));
        assert_eq!(plan["boot"], Value::Null);
        assert_eq!(plan["root"]["create"], false);
        assert_eq!(plan["root"]["partuuid"], gpt::guid_text(&root.guid));
        assert_eq!(plan["root"]["label"], "omarchy-a");
        assert_eq!(plan["present"].as_array().unwrap().len(), 7);
    }

    #[test]
    fn the_tank_pieces_come_from_the_install_tools() {
        let tar = orchard_formats::tar::write(&[
            orchard_formats::tar::Entry {
                path: "tank-lk-payload.bin",
                mode: 0o644,
                data: b"payload",
            },
            orchard_formats::tar::Entry {
                path: "tank-microloader.bin",
                mode: 0o644,
                data: &fake_header(),
            },
        ])
        .unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        let (payload, fake) = tank_pieces(&gz.finish().unwrap()).unwrap();
        assert_eq!((payload.as_slice(), fake.len()), (&b"payload"[..], 1024));
        let mut empty = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        empty.write_all(&orchard_formats::tar::write(&[]).unwrap()).unwrap();
        assert_eq!(tank_pieces(&empty.finish().unwrap()).unwrap_err().code, Code::NotFound);
    }
}
