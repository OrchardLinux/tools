//! The `mediatek-brom` boot route: a MediaTek chip's boot ROM in USB
//! download mode starts the board's own preloader from RAM, changed so it
//! reads nothing from storage and takes code over USB, and that preloader
//! starts Linux.
//!
//! On a chip that only takes signed code the ROM is unlocked first
//! ([`orchard_usb::mediatek::Download::unlock`]): the preloader goes into
//! its SRAM through the ROM's register access, is entered as a region SEND_DA
//! loaded and checked, and the ROM's own JUMP_DA starts it. Nothing is
//! written to the device's storage.
//!
//! The preloader is the board maker's, read from their update file with
//! ranges (`mediatek.toml` beside the board's `device.toml`); orchard ships
//! none. The board's peripheral firmware comes from the same update
//! ([`firmware`]). Linux follows as one package at [`PACKAGE`]: a stub that puts the
//! device tree and the initramfs in place and enters the zImage.
use orchard_boards::catalog::{Brom, Mediatek, Preloader, UpdateFirmware};
use orchard_boards::data::archive::Archive;
use orchard_cache::http::Http;
use orchard_cache::store::{sha256, Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_formats::fdt;
use orchard_usb::mediatek::Download;
use orchard_usb::{Host, Mode};
use std::time::Duration;

/// Where the preloader loads what it is sent, and starts it: DRAM.
pub const PACKAGE: u32 = 0x8000_1000;
/// Where the stub puts the device tree and the initramfs: far above where
/// the zImage unpacks the kernel (0x80008000).
const DTB: u32 = 0x8800_0000;
const INITRD: u32 = 0x8810_0000;
/// The signature space SEND_DA counts at the end of the code: the
/// preloader's check is patched out, the space is zero.
const SIGNATURE: u32 = 0x100;
/// The package's header, behind the stub: zImage offset, device tree offset
/// and size, initramfs offset and size.
const HEADER: usize = 0x100;
const ALIGN: usize = 0x1000;

/// WDT_MODE with its key (0x22) and the enable bit clear: the boot ROM's
/// watchdog keeps running once its command loop is left.
const WATCHDOG_OFF: u32 = 0x2200_0064;

/// The code the boot ROM's JUMP_DA enters (ARM): interrupts and the
/// watchdog off, the ROM's own hand-off routine called as it is before it
/// starts a preloader from storage, then the preloader with the boot
/// argument block in r4. The last five words are filled in by [`entry`].
///
/// ```text
/// cpsid if; ldr r0, =watchdog; ldr r1, =off; str r1, [r0]
/// sub sp, sp, #8; mov r0, sp; add r1, sp, #4; ldr r3, =handoff; blx r3
/// add sp, sp, #8; ldr r4, =arguments; ldr pc, =preloader
/// ```
const ENTRY: [u32; 12] = [
    0xf10c00c0, 0xe59f0024, 0xe59f1024, 0xe5801000, 0xe24dd008, 0xe1a0000d, 0xe28d1004, 0xe59f3014, 0xe12fff33, 0xe28dd008, 0xe59f400c, 0xe59ff00c,
];

/// The Linux stub (ARM, at [`PACKAGE`], MMU and caches off): copies the
/// device tree to [`DTB`] and the initramfs to [`INITRD`] as the header at
/// +0x100 places them, then enters the zImage with r0 = 0, r1 = ~0 and
/// r2 = the device tree.
///
/// ```text
///     cpsid if; ldr r8, =PACKAGE
///     ldr r4, [r8, #0x100]; ldr r5, [r8, #0x104]; ldr r6, [r8, #0x108]
///     add r0, r8, r5; mov r1, #DTB; mov r2, r6
/// 1:  ldrb r3, [r0], #1; strb r3, [r1], #1; subs r2, r2, #1; bne 1b
///     ldr r5, [r8, #0x10c]; ldr r6, [r8, #0x110]; cmp r6, #0; beq 2f
///     add r0, r8, r5; ldr r1, =INITRD; mov r2, r6
/// 3:  ldrb r3, [r0], #1; strb r3, [r1], #1; subs r2, r2, #1; bne 3b
/// 2:  add r7, r8, r4; mov r0, #0; mvn r1, #0; mov r2, #DTB; bx r7
/// ```
const STUB: [u32; 30] = [
    0xf10c00c0, 0xe59f8064, 0xe5984100, 0xe5985104, 0xe5986108, 0xe0880005, 0xe3a01322, 0xe1a02006, 0xe4d03001, 0xe4c13001, 0xe2522001, 0x1afffffb, 0xe598510c, 0xe5986110, 0xe3560000,
    0x0a000006, 0xe0880005, 0xe59f1028, 0xe1a02006, 0xe4d03001, 0xe4c13001, 0xe2522001, 0x1afffffb, 0xe0887004, 0xe3a00000, 0xe3e01000, 0xe3a02322, 0xe12fff17, PACKAGE, INITRD,
];

fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// The entry code for a chip's boot ROM and a preloader entered at
/// `preloader`.
pub fn entry(brom: &Brom, preloader: u32) -> Vec<u8> {
    let mut code = words(&ENTRY);
    code.extend(words(&[brom.watchdog, WATCHDOG_OFF, brom.handoff, brom.boot_arguments, preloader]));
    code
}

/// What goes into the boot ROM's SRAM: the entry code at the 4 KiB
/// boundary below the preloader's load address, then the preloader as the
/// ROM would place it, patched. Returns its address and the bytes.
pub fn blob(brom: &Brom, data: &Mediatek, member: &[u8]) -> Result<(u32, Vec<u8>)> {
    let p = data.preloader.as_ref().ok_or_else(|| Error::new(Code::Format, "mediatek.toml names no preloader").context("mediatek.toml"))?;
    let at = |what: &str| Error::new(Code::Format, what.to_owned()).context("mediatek.toml");
    let start = p.offset as usize;
    let image = member.get(start..start + p.length as usize).ok_or_else(|| at("the preloader is shorter than offset and length say"))?;
    if !(p.load..p.load + p.length).contains(&p.entry) {
        return Err(at("the preloader's entry lies outside it"));
    }
    let base = p.load & !0xfff;
    let code = entry(brom, p.entry);
    if (p.load - base) < code.len() as u32 {
        return Err(at("no room for the entry code below the preloader"));
    }
    let mut blob = vec![0u8; (p.load - base) as usize];
    blob[..code.len()].copy_from_slice(&code);
    blob.extend_from_slice(image);
    for patch in &data.patches {
        let old = unhex(&patch.old).ok_or_else(|| at("a patch's old bytes are no hexadecimal"))?;
        let new = unhex(&patch.new).ok_or_else(|| at("a patch's new bytes are no hexadecimal"))?;
        let here = patch.address.checked_sub(p.load).map(|o| o as usize).filter(|o| old.len() == new.len() && o + old.len() <= image.len());
        let Some(offset) = here.map(|o| o + (p.load - base) as usize) else {
            return Err(at(&format!("the patch at {:#x} lies outside the preloader or changes its length", patch.address)));
        };
        if blob[offset..offset + old.len()] != old[..] {
            return Err(at(&format!("the preloader differs at {:#x}: not the build the patches are for", patch.address)));
        }
        blob[offset..offset + new.len()].copy_from_slice(&new);
    }
    Ok((base, blob))
}

/// The board's preloader member, from the cache or the maker's update file.
pub fn preloader(store: &Store, p: &Preloader) -> Result<Vec<u8>> {
    let key = Key::Sha256(p.sha256.clone());
    if let Some(member) = store.get(&key)? {
        return Ok(member);
    }
    let fetch = || -> Result<Vec<u8>> {
        let mut archive = Archive::open(Http::new(&p.url, p.size, Duration::from_secs(60))?)?;
        archive.read(&p.member, 16 << 20)
    };
    let member = fetch().context(&p.url)?;
    if sha256(&member) != p.sha256.to_ascii_lowercase() {
        return Err(Error::new(Code::Format, format!("{} in the update file is not the one the board data names", p.member)).context(&p.url));
    }
    store.put(&key, &member)?;
    Ok(member)
}

/// The board's peripheral firmware from its maker's update, as
/// (destination, bytes): each file from the cache by its SHA-256, the
/// missing ones read in one pass over their member, inflated only as far
/// as the last of them needs. Nothing of the member is kept but the files.
pub fn firmware(store: &Store, update: &UpdateFirmware, say: &mut dyn FnMut(&str)) -> Result<Vec<(String, Vec<u8>)>> {
    let key = |sha: &str| Key::Sha256(sha.to_ascii_lowercase());
    let mut found = update.files.iter().map(|file| store.get(&key(&file.sha256))).collect::<Result<Vec<_>>>()?;
    let missing: Vec<usize> = (0..found.len()).filter(|&i| found[i].is_none()).collect();
    if !missing.is_empty() {
        say("Getting the board's peripheral firmware from its maker's update");
        let mut pick = Pick::new(missing.iter().map(|&i| (update.files[i].offset, update.files[i].bytes)));
        let compression = update.compression.as_deref();
        if let Some(other) = compression.filter(|c| *c != "brotli") {
            return Err(Error::new(Code::Format, format!("firmware compression {other} is not one orchard reads")).context("mediatek.toml"));
        }
        let read = Http::new(&update.url, update.size, Duration::from_secs(60))
            .and_then(Archive::open)
            .and_then(|mut archive| copy_member(compression, |out| archive.copy(&update.member, out), &mut pick));
        // Stopped by `pick` once it has every file: the rest of the
        // member is neither fetched nor checked; the files' hashes are.
        let picked = pick.done().ok_or_else(|| match read {
            Err(e) => e,
            Ok(_) => Error::new(Code::Format, "the member ends before the firmware files"),
        });
        for (&i, bytes) in missing.iter().zip(picked.context(&update.url)?) {
            let file = &update.files[i];
            if sha256(&bytes) != file.sha256.to_ascii_lowercase() {
                return Err(Error::new(Code::Format, format!("{} in the update file is not the one the board data names", file.from)).context(&update.url));
            }
            store.put(&key(&file.sha256), &bytes)?;
            found[i] = Some(bytes);
        }
    }
    Ok(update.files.iter().zip(found).map(|(file, bytes)| (file.destination.clone(), bytes.expect("every file found"))).collect())
}

/// Streams a member through `member` into `pick`, inflating it first where
/// the update says it is compressed.
fn copy_member(
    compression: Option<&str>,
    member: impl FnOnce(&mut dyn std::io::Write) -> Result<u64>,
    pick: &mut Pick,
) -> Result<u64> {
    match compression {
        None => member(pick),
        Some("brotli") => {
            let mut writer = brotli_decompressor::DecompressorWriter::new(&mut *pick, 64 << 10);
            let result = member(&mut writer);
            // Flush the last buffered bytes; once every range is picked, the
            // writer's refusal is what stopped the decompression early.
            let flushed = std::io::Write::flush(&mut writer);
            match result {
                Ok(bytes) => {
                    flushed?;
                    Ok(bytes)
                }
                Err(error) => {
                    let _ = flushed;
                    Err(error)
                }
            }
        }
        Some(other) => Err(Error::new(Code::Format, format!("firmware compression {other} is not one orchard reads")).context("mediatek.toml")),
    }
}

/// A writer that keeps byte ranges of what is written through it, and
/// stops the writing once it has them all.
struct Pick {
    at: u64,
    wanted: Vec<(u64, u64, Vec<u8>)>,
}

impl Pick {
    fn new(ranges: impl Iterator<Item = (u64, u64)>) -> Pick {
        Pick { at: 0, wanted: ranges.map(|(offset, bytes)| (offset, bytes, Vec::new())).collect() }
    }

    fn complete(&self) -> bool {
        self.wanted.iter().all(|(_, bytes, data)| data.len() as u64 == *bytes)
    }

    /// The ranges' bytes, in their order, once every one is whole.
    fn done(self) -> Option<Vec<Vec<u8>>> {
        self.complete().then(|| self.wanted.into_iter().map(|(_, _, data)| data).collect())
    }
}

impl std::io::Write for Pick {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.complete() {
            return Err(std::io::Error::other("every firmware file is read"));
        }
        let (start, stop) = (self.at, self.at + buf.len() as u64);
        for (offset, bytes, data) in &mut self.wanted {
            let (from, to) = ((*offset).max(start), (*offset + *bytes).min(stop));
            if from < to {
                data.extend_from_slice(&buf[(from - start) as usize..(to - start) as usize]);
            }
        }
        self.at = stop;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Linux as the preloader is sent it: the stub, its header, the zImage, the
/// device tree (with the initramfs and the command line in /chosen) and
/// the initramfs, each at a 4 KiB boundary.
pub fn package(kernel: &[u8], dtb: &[u8], initramfs: &[u8], bootargs: Option<&str>) -> Result<Vec<u8>> {
    let mut tree = fdt::Tree::read(dtb)?;
    if !tree.root.children.iter().any(|node| node.name == "chosen") {
        tree.root.children.push(fdt::Node { name: "chosen".into(), properties: Vec::new(), children: Vec::new() });
    }
    let chosen = tree.root.children.iter_mut().find(|node| node.name == "chosen").expect("added above");
    if !initramfs.is_empty() {
        chosen.set("linux,initrd-start", INITRD.to_be_bytes().to_vec());
        chosen.set("linux,initrd-end", (INITRD + initramfs.len() as u32).to_be_bytes().to_vec());
    }
    if let Some(bootargs) = bootargs {
        chosen.set("bootargs", [bootargs.as_bytes(), b"\0"].concat());
    }
    let dtb = tree.write();
    let round = |n: usize| n.div_ceil(ALIGN) * ALIGN;
    let kernel_at = ALIGN;
    let dtb_at = kernel_at + round(kernel.len());
    let initramfs_at = dtb_at + round(dtb.len());
    if (INITRD - DTB) as usize <= dtb.len() || PACKAGE as usize + initramfs_at + initramfs.len() >= DTB as usize {
        return Err(Error::new(Code::Format, "the kernel and initramfs are too large for the package's place in RAM"));
    }
    let mut out = vec![0u8; ALIGN];
    let stub = words(&STUB);
    out[..stub.len()].copy_from_slice(&stub);
    let header = [kernel_at, dtb_at, dtb.len(), if initramfs.is_empty() { 0 } else { initramfs_at }, initramfs.len()];
    for (n, value) in header.iter().enumerate() {
        out[HEADER + 4 * n..HEADER + 4 * n + 4].copy_from_slice(&(*value as u32).to_le_bytes());
    }
    out.extend_from_slice(kernel);
    out.resize(dtb_at, 0);
    out.extend_from_slice(&dtb);
    out.resize(initramfs_at, 0);
    out.extend_from_slice(initramfs);
    out.resize(out.len().div_ceil(4) * 4, 0);
    Ok(out)
}

/// Takes the session's device from the boot ROM's download mode into the
/// Linux of `package`, which then shows up on USB by itself. A device that
/// waits in the preloader already (an earlier start ended there; the patched
/// preloader waits as long as it takes) goes on from there.
pub fn start(session: &mut Session<Host>, cpid: u32, brom: &Brom, (base, blob): (u32, &[u8]), package: &[u8], say: &mut dyn FnMut(&str)) -> Result<()> {
    let device = session.check()?.clone();
    if device.mode == Mode::Preloader {
        say("The preloader is waiting already: Linux goes to it");
        return send_linux(session, package, say);
    }
    if device.mode != Mode::Brom {
        return Err(Error::new(Code::Unsupported, format!("the device is in {} mode, not the boot ROM's download mode", device.mode.as_str())));
    }
    let mut rom = Download::open(&device).map_err(usb::error)?;
    rom.handshake(session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    let code = rom.hw_code(session.timeout(Duration::from_secs(5))?).map_err(usb::error)?;
    if u32::from(code) != cpid {
        return Err(Error::new(Code::Unsupported, format!("the boot ROM reports chip {code:#x}, the board's is {cpid:#x}")));
    }
    let config = rom.target_config(session.timeout(Duration::from_secs(5))?).map_err(usb::error)?;
    say(&format!("Boot ROM of chip {code:#x}, security {:#x}", config.0));
    rom.unlock(brom.register_access, brom.watchdog, session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    say("Loading the preloader into the boot ROM's SRAM");
    rom.write(base, blob, session.timeout(Duration::from_secs(30))?).map_err(usb::error)?;
    if rom.read(base, blob.len(), session.timeout(Duration::from_secs(30))?).map_err(usb::error)? != blob {
        return Err(Error::new(Code::Io, "the preloader read back from SRAM differs from what was written"));
    }
    // As SEND_DA leaves a checked region: one entry, and the mark.
    let length = blob.len() as u32;
    let entry = [base, length, base + length, 0].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let ranges = [base, base + length].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let timeout = session.timeout(Duration::from_secs(10))?;
    rom.write(brom.da_regions + 4, &entry, timeout).map_err(usb::error)?;
    rom.write(brom.da_regions + 0xa4, &ranges, timeout).map_err(usb::error)?;
    rom.write(brom.da_regions, &1u32.to_le_bytes(), timeout).map_err(usb::error)?;
    let config = u32::from_le_bytes(rom.read(brom.da_config, 4, timeout).map_err(usb::error)?.try_into().expect("four bytes"));
    if config != 0 {
        let wants = u32::from_le_bytes(rom.read(config + 0x28, 4, timeout).map_err(usb::error)?.try_into().expect("four bytes"));
        if wants & 1 != 0 {
            rom.write(config + 0x2c, &1u32.to_le_bytes(), timeout).map_err(usb::error)?;
        }
    }
    rom.write(brom.da_verified, &[1], timeout).map_err(usb::error)?;
    say("Starting the preloader");
    if rom.jump_da(base, timeout).map_err(usb::error)? == orchard_usb::Sent::Unconfirmed {
        say("The boot ROM's answer to the start was lost; only the preloader showing up confirms it");
    }
    drop(rom);

    say("Waiting for the preloader");
    session.wait_for(Mode::Preloader, Duration::from_secs(30))?;
    send_linux(session, package, say)
}

/// The package to the preloader, and started.
fn send_linux(session: &mut Session<Host>, package: &[u8], say: &mut dyn FnMut(&str)) -> Result<()> {
    let device = session.check()?.clone();
    let mut preloader = Download::open(&device).map_err(usb::error)?;
    preloader.handshake(session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    let mut data = package.to_vec();
    data.resize(data.len() + SIGNATURE as usize, 0);
    say(&format!("Sending Linux ({} KiB)", data.len() / 1024));
    preloader.send_da(PACKAGE, &data, SIGNATURE, session.timeout(Duration::from_secs(180))?).map_err(usb::error)?;
    match preloader.jump_da(PACKAGE, session.timeout(Duration::from_secs(10))?).map_err(usb::error)? {
        orchard_usb::Sent::Acknowledged => say("The preloader started Linux"),
        orchard_usb::Sent::Unconfirmed => say("The preloader's answer to the start was lost; only Linux showing up confirms it"),
    }
    Ok(())
}

/// Linux to boot: the kernel (a zImage), the board's device tree, the
/// initramfs and the command line.
pub struct Linux<'a> {
    pub kernel: &'a [u8],
    pub tree: &'a [u8],
    pub initramfs: &'a [u8],
    pub bootargs: Option<&'a str>,
}

/// Starts `linux` on the session's device, a `board` in MediaTek's download
/// mode: everything a start needs from the board data and the cache.
pub fn boot(catalog: &orchard_boards::catalog::Catalog, store: &Store, board: &str, session: &mut Session<Host>, linux: &Linux, say: &mut dyn FnMut(&str)) -> Result<()> {
    if linux.kernel.get(0x24..0x28) != Some(&0x016f_2818u32.to_le_bytes()[..]) {
        return Err(Error::new(Code::Format, "the kernel is no 32-bit ARM zImage"));
    }
    let board = catalog.board(board)?;
    let chip = catalog.board_chip(&board)?;
    let brom = chip.brom.as_ref().ok_or_else(|| Error::new(Code::Unsupported, format!("{} is no MediaTek board the mediatek-brom route knows", board.name)))?;
    let package = package(linux.kernel, linux.tree, linux.initramfs, linux.bootargs)?;
    let data = board.mediatek()?;
    let preloader_data = data.preloader.as_ref().ok_or_else(|| Error::new(Code::Format, "mediatek.toml names no preloader").context("mediatek.toml"))?;
    say("Getting the board's preloader from its maker's update");
    let member = preloader(store, preloader_data)?;
    let (base, blob) = blob(brom, &data, &member)?;
    start(session, board.chip, brom, (base, &blob), &package, say)
}

/// What a device in MediaTek's download mode says of itself when asked: its
/// chip's hardware code and the id of the unit, made from its ME_ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub chip: u32,
    pub id: String,
}

/// The units asked this run, by USB port and address: a boot ROM is asked
/// once each time it enumerates; the preloader it starts keeps its id.
static UNITS: std::sync::Mutex<Vec<(String, u8, Unit)>> = std::sync::Mutex::new(Vec::new());

/// The unit of a device in the boot ROM's download mode or its preloader.
/// The boot ROM shows nothing of itself on USB: it is asked (a handshake,
/// GET_HW_CODE and GET_ME_ID, which it answers locked as unlocked). None for
/// a device that can't be asked (another program has it) or other modes.
pub fn unit(device: &orchard_usb::Device) -> Option<Unit> {
    let mut units = UNITS.lock().expect("units lock");
    let known = |l: &str, a: Option<u8>| units.iter().find(|(location, address, _)| location == l && a.is_none_or(|a| a == *address)).map(|(_, _, unit)| unit.clone());
    match device.mode {
        Mode::Brom => {
            if let Some(unit) = known(&device.location, Some(device.address)) {
                return Some(unit);
            }
            let unit = ask(device).ok()?;
            units.retain(|(location, _, _)| *location != device.location);
            units.push((device.location.clone(), device.address, unit.clone()));
            Some(unit)
        }
        // Started from the boot ROM at that port.
        Mode::Preloader => known(&device.location, None),
        _ => None,
    }
}

fn ask(device: &orchard_usb::Device) -> std::result::Result<Unit, orchard_usb::Error> {
    let mut rom = Download::open(device)?;
    rom.handshake(Duration::from_secs(3))?;
    let chip = u32::from(rom.hw_code(Duration::from_secs(2))?);
    let me_id = rom.me_id(Duration::from_secs(2))?;
    Ok(Unit { chip, id: id_of(&me_id) })
}

/// The id a unit goes by in place of an ECID (hexadecimal, as the install
/// system reports it back): made from its ME_ID, which itself is never
/// shown, as an Orchard system's id is made from a serial number.
pub fn id_of(me_id: &[u8]) -> String {
    let text: String = me_id.iter().map(|b| format!("{b:02x}")).collect();
    let digest = sha256(format!("orchard-mediatek-{text}").as_bytes());
    let value = u64::from_str_radix(&digest[..12], 16).expect("hexadecimal") | 1 << 47;
    format!("{value:x}")
}

/// The boards of the data on the chip with hardware code `chip` whose chip
/// has a boot ROM route: a boot ROM tells chips apart, not boards.
pub fn boards(catalog: &orchard_boards::catalog::Catalog, chip: u32) -> Vec<orchard_boards::catalog::Board> {
    let names = catalog.boards().unwrap_or_default();
    names
        .into_iter()
        .filter_map(|name| catalog.board(&name).ok())
        .filter(|board| board.chip == chip && catalog.board_chip(board).is_ok_and(|c| c.brom.is_some()))
        .collect()
}

/// A session on the device in MediaTek's download mode that goes by `id`.
pub fn session_for(id: &str) -> Result<Option<Session<Host>>> {
    let listed = orchard_usb::list().map_err(usb::error)?;
    let Some(device) = listed.into_iter().find(|d| matches!(d.mode, Mode::Brom | Mode::Preloader) && unit(d).is_some_and(|u| u.id == id)) else {
        return Ok(None);
    };
    let selector = orchard_device::select::Selector { ecid: None, location: Some(device.location), mode: None, ..Default::default() };
    Session::start(Host, &selector, None).map(Some)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_boards::catalog::Patch;

    fn brom() -> Brom {
        Brom { register_access: 0xb740, watchdog: 0x1000_7000, da_regions: 0x1031dc, da_verified: 0x1028a4, da_config: 0x1027f0, handoff: 0xabe9, boot_arguments: 0x100040 }
    }

    fn data(patches: Vec<Patch>) -> Mediatek {
        let preloader = Preloader { url: String::new(), size: 0, member: String::new(), sha256: String::new(), offset: 0x10, length: 0x400, load: 0x200d00, entry: 0x201000 };
        Mediatek { schema: 1, preloader: Some(preloader), patches, firmware: None }
    }

    #[test]
    fn the_id_is_hex_without_leading_zeros_and_hides_the_me_id() {
        let me_id = [0x12u8; 16];
        let one = id_of(&me_id);
        assert_eq!(one.len(), 12);
        assert!(u64::from_str_radix(&one, 16).is_ok());
        assert_eq!(orchard_usb::ecid_key(&one), one);
        assert_eq!(one, id_of(&me_id));
        assert_ne!(one, id_of(&[0x13u8; 16]));
        assert!(!one.contains("1212"));
    }

    #[test]
    fn the_entry_code_matches_the_assembled_one() {
        // clang --target=armv7a-none-eabi of the listing above (2026-12-21).
        let code = entry(&brom(), 0x201000);
        assert_eq!(code.len(), 0x44);
        assert_eq!(&code[0x30..], &words(&[0x1000_7000, 0x2200_0064, 0xabe9, 0x100040, 0x201000])[..]);
        assert_eq!(&code[0x1c..0x20], &0xe59f3014u32.to_le_bytes());
    }

    #[test]
    fn the_blob_holds_the_entry_and_the_patched_preloader() {
        let mut member = vec![0u8; 0x10];
        member.extend((0..0x400).map(|n| n as u8));
        let at = 0x200d00 + 0x20;
        let (base, blob) = blob(&brom(), &data(vec![Patch { address: at, old: "2021".into(), new: "00bf".into(), why: String::new() }]), &member).unwrap();
        assert_eq!(base, 0x200000);
        assert_eq!(blob.len(), 0xd00 + 0x400);
        assert_eq!(&blob[..0x44], &entry(&brom(), 0x201000)[..]);
        assert_eq!(&blob[0xd20..0xd22], &[0x00, 0xbf]);
        assert_eq!(blob[0xd22], 0x22);
    }

    #[test]
    fn a_patch_for_another_build_is_refused() {
        let member = vec![0u8; 0x410];
        let patch = Patch { address: 0x200d20, old: "2021".into(), new: "00bf".into(), why: String::new() };
        let error = blob(&brom(), &data(vec![patch]), &member).unwrap_err();
        assert!(error.to_string().contains("not the build"), "{error}");
    }

    #[test]
    fn the_package_places_the_parts_and_names_the_initramfs() {
        let mut root = fdt::Node { name: String::new(), properties: Vec::new(), children: Vec::new() };
        root.set("#address-cells", 1u32.to_be_bytes().to_vec());
        let dtb = fdt::Tree { root, reservations: Vec::new(), boot_cpu: 0 }.write();
        let kernel = vec![0xaa; 0x1800];
        let initramfs = vec![0xbb; 0x10];
        let package = package(&kernel, &dtb, &initramfs, Some("console=ttyS0")).unwrap();
        let word = |at: usize| u32::from_le_bytes(package[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(&package[..8], &words(&STUB[..2])[..]);
        assert_eq!(word(0x100), 0x1000);
        assert_eq!(word(0x104), 0x3000);
        assert_eq!(&package[0x1000..0x2800], &kernel[..]);
        let tree = fdt::Tree::read(&package[0x3000..0x3000 + word(0x108)]).unwrap();
        let chosen = tree.root.children.iter().find(|n| n.name == "chosen").unwrap();
        let property = |name: &str| chosen.properties.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(property("linux,initrd-start"), INITRD.to_be_bytes());
        assert_eq!(property("linux,initrd-end"), (INITRD + 0x10).to_be_bytes());
        assert_eq!(property("bootargs"), b"console=ttyS0\0");
        assert_eq!(&package[word(0x10c)..word(0x10c) + 0x10], &initramfs[..]);
        assert_eq!(word(0x110), 0x10);
    }

    #[test]
    fn pick_keeps_the_ranges_and_stops_once_it_has_them() {
        use std::io::Write;
        let mut pick = Pick::new([(3u64, 4u64), (9, 2)].into_iter());
        pick.write_all(b"0123").unwrap();
        pick.write_all(b"456789").unwrap();
        pick.write_all(b"ab").unwrap();
        assert!(pick.write_all(b"cd").is_err(), "stops once complete");
        assert_eq!(pick.done().unwrap(), vec![b"3456".to_vec(), b"9a".to_vec()]);
        let mut short = Pick::new([(3u64, 4u64)].into_iter());
        short.write_all(b"0123").unwrap();
        assert!(short.done().is_none());
    }
    #[test]
    fn brotli_compressed_members_are_inflated_before_picking() {
        // python3 -c 'import brotli; print(brotli.compress(b"hello, onyx firmware\n").hex())'
        let hex = "0b0a8068656c6c6f2c206f6e7978206669726d776172650a03";
        let compressed: Vec<u8> = (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let mut pick = Pick::new([(0u64, 5u64), (7, 4)].into_iter());
        copy_member(Some("brotli"), |out| {
            out.write_all(&compressed)?;
            Ok(compressed.len() as u64)
        }, &mut pick).unwrap();
        assert_eq!(pick.done().unwrap(), vec![b"hello".to_vec(), b"onyx".to_vec()]);
        let mut pick = Pick::new([(0u64, 1u64)].into_iter());
        let error = copy_member(Some("zstd"), |out| Ok(out.write(b"x")? as u64), &mut pick).unwrap_err();
        assert_eq!(error.code, Code::Format);
    }

}
