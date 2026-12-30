//! The lk2nd route: a Qualcomm phone whose boot partition holds lk2nd, a
//! second-stage bootloader that offers fastboot where the maker's bootloader
//! has none (Samsung). Linux goes to it as an Android boot image, sent with
//! fastboot and started from RAM: the kernel with its device tree after it
//! (lk2nd picks that tree, fills in memory, command line and RAM disk) and
//! the initramfs. Nothing is written to the phone for that.
//!
//! A Samsung phone without lk2nd gets it in Samsung's download mode
//! ([`put`]): the chip's pinned lk2nd build goes into the partition download
//! mode names `BOOT`, in place of Android's kernel, and the phone restarts
//! into lk2nd's fastboot. A Galaxy on Samsung's own Exynos chip takes U-Boot
//! the same way ([`Loader`]): lk2nd is for Qualcomm's.
use crate::mediatek::Linux;
use orchard_boards::catalog::{Board, Catalog, Lk2nd};
use orchard_cache::store::{sha256, Store};
use orchard_cache::{Code, Error, Result};
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_formats::android_bootimg::{BootImage, Layout};
use orchard_formats::samsung_pit::{self, Pit};
use orchard_usb::fastboot::Fastboot;
use orchard_usb::odin::Odin;
use orchard_usb::{Host, Mode};
use std::time::Duration;

/// Starts `linux` on the session's device, a `board` waiting in lk2nd's
/// fastboot.
pub fn boot(
    catalog: &Catalog,
    board: &str,
    session: &mut Session<Host>,
    linux: &Linux,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    if linux.kernel.get(0x24..0x28) != Some(&0x016f_2818u32.to_le_bytes()[..]) {
        return Err(Error::new(
            Code::Format,
            "the kernel is no 32-bit ARM zImage",
        ));
    }
    let board = catalog.board(board)?;
    let data = board.android_boot()?;
    let image = image(linux, &data)?;

    let device = session.check()?.clone();
    if device.mode != Mode::Fastboot {
        return Err(Error::new(
            Code::Unsupported,
            format!(
                "the device is in {} mode, not lk2nd's fastboot",
                device.mode.as_str()
            ),
        ));
    }
    let mut fastboot = Fastboot::open(&device).map_err(usb::error)?;
    // lk2nd names the board it found itself on; the image is for that one.
    let found = fastboot
        .getvar("lk2nd:compatible", session.timeout(Duration::from_secs(5))?)
        .map_err(usb::error)?;
    if !board.dt_compatible.iter().any(|c| *c == found) {
        return Err(Error::new(
            Code::Unsupported,
            format!("lk2nd reports {found}, not {}", board.display_name),
        ));
    }
    say(&format!(
        "Sending Linux to lk2nd ({} MB)",
        image.len().div_ceil(1 << 20)
    ));
    fastboot
        .download(&image, session.timeout(Duration::from_secs(120))?)
        .map_err(usb::error)?;
    say("Starting Linux from RAM");
    if fastboot
        .boot(session.timeout(Duration::from_secs(10))?)
        .map_err(usb::error)?
        == orchard_usb::Sent::Unconfirmed
    {
        say("lk2nd's answer to the start was lost; only Linux showing up confirms it");
    }
    Ok(())
}

/// Starts `linux` on the session's device, a `board` waiting in U-Boot's
/// fastboot.
pub fn boot_uboot(
    catalog: &Catalog,
    board: &str,
    session: &mut Session<Host>,
    linux: &Linux,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    let board = catalog.board(board)?;
    let chip = catalog.board_chip(&board)?;
    let data = chip.uboot.ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!("{}'s chip has no U-Boot data", board.display_name),
        )
    })?;
    let image = uboot_image(linux, data.kernel_address)?;
    let device = session.check()?.clone();
    let found = unit(&device)
        .filter(|unit| unit.loader == Loader::UBoot)
        .ok_or_else(|| Error::new(Code::Unsupported, "the phone isn't in U-Boot's fastboot"))?;
    if !board.dt_compatible.contains(&found.compatible) {
        return Err(Error::new(
            Code::Unsupported,
            format!(
                "U-Boot reports {}, not {}",
                found.compatible, board.display_name
            ),
        ));
    }
    let mut fastboot = Fastboot::open(&device).map_err(usb::error)?;
    say(&format!(
        "Sending Linux to U-Boot ({} MB)",
        image.len().div_ceil(1 << 20)
    ));
    fastboot
        .download(&image, session.timeout(Duration::from_secs(120))?)
        .map_err(usb::error)?;
    say("Starting Linux from RAM");
    if fastboot
        .boot(session.timeout(Duration::from_secs(10))?)
        .map_err(usb::error)?
        == orchard_usb::Sent::Unconfirmed
    {
        say("U-Boot's answer to the start was lost; only Linux showing up confirms it");
    }
    Ok(())
}

/// The Android boot image U-Boot starts a 64-bit `linux` from: the kernel,
/// which it unpacks to `address`, the initramfs and the device tree, which
/// it takes from where they are in the image.
pub fn uboot_image(linux: &Linux, address: u32) -> Result<Vec<u8>> {
    let packed = linux.kernel.starts_with(&[0x1f, 0x8b]);
    if !packed && linux.kernel.get(0x38..0x3c) != Some(b"ARM\x64") {
        return Err(Error::new(
            Code::Format,
            "the kernel is no 64-bit ARM Image or Image.gz",
        ));
    }
    if !linux.tree.starts_with(&[0xd0, 0x0d, 0xfe, 0xed]) {
        return Err(Error::new(Code::Format, "the device tree is none"));
    }
    BootImage {
        layout: Layout {
            base: 0,
            kernel_offset: address,
            ramdisk_offset: 0,
            second_offset: 0,
            tags_offset: 0,
            page_size: 4096,
        },
        kernel: linux.kernel.to_vec(),
        ramdisk: linux.initramfs.to_vec(),
        second: Vec::new(),
        dtb: linux.tree.to_vec(),
        cmdline: linux.bootargs.unwrap_or("").trim().to_owned(),
        name: "orchard".to_string(),
    }
    .build()
    .map_err(|e| Error::new(Code::Format, e.0))
}

/// The partition Samsung's download mode keeps the Android boot image in,
/// where lk2nd goes (lk2nd's README, "Installation": `heimdall flash --BOOT
/// lk2nd.img`).
pub const SAMSUNG_BOOT: &str = "BOOT";

/// The second-stage bootloader orchard puts into a Galaxy's boot partition:
/// it offers fastboot, which Samsung's own has not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loader {
    /// On Qualcomm's chips: the chip data's pinned release.
    Lk2nd,
    /// On Samsung's Exynos: built by orchard's recipe (`boot/u-boot`).
    UBoot,
}

impl Loader {
    pub fn name(self) -> &'static str {
        match self {
            Loader::Lk2nd => "lk2nd",
            Loader::UBoot => "U-Boot",
        }
    }

    /// The boot route that starts Linux from it (routes.toml).
    pub fn route(self) -> &'static str {
        match self {
            Loader::Lk2nd => "lk2nd",
            Loader::UBoot => "u-boot",
        }
    }
}

/// The boards of the data orchard puts a [`Loader`] on in Samsung's
/// download mode.
pub fn samsung_boards(catalog: &Catalog) -> Vec<Board> {
    catalog
        .boards()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| catalog.board(&name).ok())
        .filter(|board| samsung_loader(catalog, board).is_some())
        .collect()
}

/// What orchard puts on `board` in Samsung's download mode, where it is a
/// Samsung phone: lk2nd where the chip has a pinned one and the board's
/// Android boot image data is there, U-Boot where the chip says how it is
/// configured.
pub fn samsung_loader(catalog: &Catalog, board: &Board) -> Option<Loader> {
    if board.maker != "samsung" {
        return None;
    }
    let chip = catalog.board_chip(board).ok()?;
    if chip.uboot.is_some() {
        return Some(Loader::UBoot);
    }
    (chip.lk2nd.is_some() && board.android_boot().is_ok()).then_some(Loader::Lk2nd)
}

/// The chip's pinned lk2nd image: from the cache, else downloaded and
/// checked against its hash.
pub fn lk2nd_image(store: &Store, pinned: &Lk2nd) -> Result<Vec<u8>> {
    let path = store.fetch(&pinned.url, &pinned.sha256, pinned.size)?;
    let image = std::fs::read(&path)?;
    if image.len() as u64 != pinned.size || !image.starts_with(b"ANDROID!") {
        return Err(Error::new(
            Code::Format,
            format!(
                "lk2nd {} is not the Android boot image the chip data names",
                pinned.version
            ),
        ));
    }
    Ok(image)
}

/// The image of `board`'s lk2nd, by its chip's pin ([`lk2nd_image`]).
pub fn pinned_image(
    catalog: &Catalog,
    store: &Store,
    board: &Board,
    say: &mut dyn FnMut(&str),
) -> Result<Vec<u8>> {
    let chip = catalog.board_chip(board)?;
    let pinned = chip.lk2nd.as_ref().ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!("the data has no lk2nd for {}", chip.name),
        )
    })?;
    say(&format!("Getting lk2nd {}", pinned.version));
    lk2nd_image(store, pinned)
}

/// Writes `image`, a `loader`, into the `BOOT` partition of the session's
/// device, in Samsung's download mode, and restarts it; the loader's
/// fastboot is what it starts into then (lk2nd 23.1 `app/aboot/aboot.c`:
/// Volume Down held, or nothing else to start; U-Boot by itself). Android's
/// kernel is replaced: approval for that is the caller's to have.
pub fn put(
    loader: Loader,
    image: &[u8],
    session: &mut Session<Host>,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    let name = loader.name();
    if !image.starts_with(b"ANDROID!") {
        return Err(Error::new(
            Code::Format,
            format!("the {name} image is no Android boot image"),
        ));
    }
    let device = session.check()?.clone();
    if device.mode != Mode::SamsungDownload {
        return Err(Error::new(
            Code::Unsupported,
            format!(
                "the device is in {} mode, not Samsung's download mode",
                device.mode.as_str()
            ),
        ));
    }
    let mut odin = Odin::open(&device).map_err(usb::error)?;
    let t = |s| session.timeout(Duration::from_secs(s));
    odin.handshake(t(5)?).map_err(usb::error)?;
    odin.begin_session(t(10)?).map_err(usb::error)?;
    odin.total_bytes(image.len() as u64, t(10)?)
        .map_err(usb::error)?;
    let pit = odin.pit(t(30)?).map_err(usb::error)?;
    if let Ok(pit) = Pit::parse(&pit) {
        say(&format!(
            "The phone's partition table: {} {}, {} entries",
            pit.com_tar2,
            pit.cpu_bl_id,
            pit.entries.len()
        ));
        fits_chip(loader, &pit.cpu_bl_id)?;
    }
    let entry = boot_entry(name, &pit, image.len())?;
    say(&format!(
        "Writing {name} into {SAMSUNG_BOOT} ({} KB)",
        image.len().div_ceil(1000)
    ));
    odin.flash(
        entry.identifier,
        entry.device_type,
        image,
        t(180)?,
        &mut |_| {},
    )
    .map_err(usb::error)?;
    odin.end_session(t(10)?).map_err(usb::error)?;
    if odin.reboot(t(10)?).map_err(usb::error)? == orchard_usb::Sent::Unconfirmed {
        say(&format!(
            "The phone's answer to the restart was lost; only {name} showing up confirms it"
        ));
    }
    Ok(())
}

/// Refuses a loader made for the other maker's chips, whatever board was
/// named: the PIT of a phone on Samsung's own Exynos names its chip
/// `LSI<number>` (`LSI7420` on the Galaxy S6).
fn fits_chip(loader: Loader, chip: &str) -> Result<()> {
    if chip.starts_with("LSI") == (loader == Loader::UBoot) {
        return Ok(());
    }
    Err(Error::new(
        Code::Unsupported,
        format!(
            "the phone's chip is {chip}, and {} isn't made for it; nothing was written",
            loader.name()
        ),
    )
    .hint("name the phone's board with --device"))
}

/// The PIT's `BOOT` entry, where `bytes` of the loader `name` go: one the
/// application processor writes, large enough.
fn boot_entry(name: &str, pit: &[u8], bytes: usize) -> Result<samsung_pit::Entry> {
    let pit = Pit::parse(pit).map_err(|e| Error::new(Code::Format, e.0))?;
    let entry = pit.find(SAMSUNG_BOOT).ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!("the phone's partition table has no {SAMSUNG_BOOT}"),
        )
    })?;
    if entry.binary_type != samsung_pit::BINARY_APPLICATION {
        return Err(Error::new(
            Code::Unsupported,
            format!("{SAMSUNG_BOOT} is the modem's, not written this way"),
        ));
    }
    match entry.bytes() {
        Some(size) if size >= bytes as u64 => Ok(entry.clone()),
        Some(size) => Err(Error::new(
            Code::TooLarge,
            format!("{name} ({bytes} bytes) is larger than {SAMSUNG_BOOT} ({size} bytes)"),
        )),
        None => Err(Error::new(
            Code::Unsupported,
            format!("{SAMSUNG_BOOT} is on storage of kind {}", entry.device_type),
        )),
    }
}

/// The Android boot image for `linux` on a board with `data`: the payload's
/// kernel arguments, then the board's.
pub fn image(linux: &Linux, data: &orchard_boards::catalog::AndroidBoot) -> Result<Vec<u8>> {
    if let Some(top) = zimage_top(linux.kernel) {
        let room = u64::from(data.tags_offset.saturating_sub(data.kernel_offset));
        if top > room {
            return Err(Error::new(
                Code::TooLarge,
                format!(
                    "the kernel needs {} KiB to unpack itself, and lk2nd puts the device tree \
                     {} KiB above it: build fewer drivers into the kernel",
                    top.div_ceil(1024),
                    room / 1024
                ),
            ));
        }
    }
    let mut kernel = linux.kernel.to_vec();
    kernel.extend_from_slice(linux.tree);
    let cmdline = [linux.bootargs.unwrap_or(""), &data.cmdline]
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let image = BootImage {
        layout: Layout {
            base: data.base,
            kernel_offset: data.kernel_offset,
            ramdisk_offset: data.ramdisk_offset,
            second_offset: data.second_offset,
            tags_offset: data.tags_offset,
            page_size: data.page_size,
        },
        kernel,
        ramdisk: linux.initramfs.to_vec(),
        second: Vec::new(),
        dtb: Vec::new(),
        cmdline,
        name: "orchard".to_string(),
    };
    image.build().map_err(|e| Error::new(Code::Format, e.0))
}

/// How far above its load address a 32-bit zImage writes before Linux
/// runs, from the zImage's own header and table: it unpacks the kernel to
/// where it was loaded, so it first moves itself above the unpacked kernel,
/// with its stack and its heap. What lies below that (the device tree, where
/// lk2nd put it) is overwritten, and the kernel starts without one. None for
/// anything but such a zImage.
fn zimage_top(kernel: &[u8]) -> Option<u64> {
    let word = |at: usize| {
        let bytes = kernel.get(at..at.checked_add(4)?)?;
        Some(u64::from(u32::from_le_bytes(bytes.try_into().ok()?)))
    };
    if word(0x24)? != 0x016f_2818 || word(0x34)? != 0x4545_4545 {
        return None;
    }
    let size = word(0x2c)?.checked_sub(word(0x28)?)?;
    let table = usize::try_from(word(0x38)?).ok()?;
    if word(table + 4)? != 0x5a53_4c4b {
        return None;
    }
    let unpacked = word(usize::try_from(word(table + 8)?).ok()?)?;
    let (bss, text_offset, heap) = (word(table + 12)?, word(table + 16)?, word(table + 20)?);
    // The zImage's own data, stack and the page tables it builds come on
    // top of its file size: 64 KiB covers them.
    let moved = unpacked + size + heap + 0x1_0000;
    Some(text_offset.saturating_sub(0x8000) + moved.max(unpacked + bss))
}

/// What the loader says of a phone: the board it found (its device tree
/// compatible) and the id the unit goes by in place of an ECID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub loader: Loader,
    pub compatible: String,
    pub id: String,
}

/// The units asked this run, by USB port and address.
static UNITS: std::sync::Mutex<Vec<(String, u8, Unit)>> = std::sync::Mutex::new(Vec::new());

/// The device tree compatible U-Boot's `product` stands for: its boards
/// answer `<maker>-<codename>` (`samsung-zeroflte` from Exynos U-Boot's
/// `exynos_env_setup`, `amazon-onyx` from onyx's `board` environment).
fn uboot_compatible(product: &str) -> Option<String> {
    let (maker, codename) = product.split_once('-')?;
    (!maker.is_empty() && !codename.is_empty()).then(|| format!("{maker},{codename}"))
}

/// The unit of a phone in lk2nd's or U-Boot's fastboot, asked once each time
/// it enumerates. None for a device that can't be asked or another
/// bootloader (no `lk2nd:compatible`, and no Samsung board's `product`).
pub fn unit(device: &orchard_usb::Device) -> Option<Unit> {
    if device.mode != Mode::Fastboot {
        return None;
    }
    let mut units = UNITS.lock().expect("units lock");
    if let Some((_, _, unit)) = units
        .iter()
        .find(|(location, address, _)| *location == device.location && *address == device.address)
    {
        return Some(unit.clone());
    }
    let trace = std::env::var_os("ORCHARD_TRACE_FASTBOOT").is_some();
    let note = |what: &str| {
        if trace {
            orchard_cache::note!(
                "[lk2nd unit {} @{}] {what}",
                device.location, device.address
            )
        }
    };
    note("open");
    let mut fastboot = Fastboot::open(device)
        .map_err(|e| note(&format!("open failed: {e}")))
        .ok()?;
    let mut ask = |name: &str| {
        fastboot
            .getvar(name, Duration::from_secs(2))
            .map_err(|e| note(&format!("getvar {name} failed: {e}")))
            .ok()
    };
    let (loader, compatible) = match ask("lk2nd:compatible") {
        Some(compatible) => (Loader::Lk2nd, compatible),
        None => (Loader::UBoot, uboot_compatible(&ask("product")?)?),
    };
    let serial = ask("serialno")?;
    note(&format!("found {compatible}"));
    let unit = Unit {
        loader,
        compatible,
        id: id_of(&serial),
    };
    units.retain(|(location, _, _)| *location != device.location);
    units.push((device.location.clone(), device.address, unit.clone()));
    Some(unit)
}

/// A session on the phone in lk2nd's fastboot that goes by `id`.
pub fn session_for(id: &str) -> Result<Option<Session<Host>>> {
    let listed = orchard_usb::list().map_err(usb::error)?;
    let Some(device) = listed
        .into_iter()
        .find(|d| d.mode == Mode::Fastboot && unit(d).is_some_and(|u| u.id == id))
    else {
        return Ok(None);
    };
    let selector = orchard_device::select::Selector { ecid: None, location: Some(device.location), mode: None, ..Default::default() };
    Session::start(Host, &selector, None).map(Some)
}

/// The id a unit goes by in place of an ECID, made from the bootloader's
/// serial number, which itself is never shown (as mediatek::id_of).
pub fn id_of(serial: &str) -> String {
    let digest = sha256(format!("orchard-fastboot-{serial}").as_bytes());
    let value = u64::from_str_radix(&digest[..12], 16).expect("hexadecimal") | 1 << 47;
    format!("{value:x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_boards::catalog::AndroidBoot;

    fn klte() -> AndroidBoot {
        AndroidBoot {
            schema: 1,
            base: 0,
            kernel_offset: 0x8000,
            ramdisk_offset: 0x0200_0000,
            second_offset: 0x00f0_0000,
            tags_offset: 0x01e0_0000,
            page_size: 2048,
            cmdline: "msm.allow_vram_carveout=1".to_string(),
            source: "test".to_string(),
        }
    }

    #[test]
    fn a_loader_goes_only_onto_the_chips_it_is_for() {
        assert!(fits_chip(Loader::UBoot, "LSI7420").is_ok());
        assert!(fits_chip(Loader::Lk2nd, "MSM8974").is_ok());
        assert!(fits_chip(Loader::Lk2nd, "LSI7420").is_err());
        assert!(fits_chip(Loader::UBoot, "MSM8974").is_err());
    }

    #[test]
    fn u_boots_image_keeps_the_tree_apart_and_takes_only_64_bit_kernels() {
        let mut kernel = vec![0u8; 0x40];
        kernel[0x38..0x3c].copy_from_slice(b"ARM\x64");
        let linux = |kernel| Linux {
            kernel,
            tree: b"\xd0\x0d\xfe\xed tree",
            initramfs: b"cpio",
            bootargs: Some("rdinit=/init"),
        };
        let image =
            BootImage::parse(&uboot_image(&linux(&kernel), 0x5000_0000).unwrap()).unwrap();
        assert_eq!(image.kernel, kernel);
        assert_eq!(image.dtb, b"\xd0\x0d\xfe\xed tree");
        assert_eq!(image.ramdisk, b"cpio");
        assert_eq!(image.cmdline, "rdinit=/init");
        assert_eq!(image.layout.kernel_offset, 0x5000_0000);
        assert!(uboot_image(&linux(b"\x1f\x8b gzip"), 0x5000_0000).is_ok());
        assert!(uboot_image(&linux(&[0; 0x40]), 0x5000_0000).is_err());
    }

    #[test]
    fn the_image_carries_kernel_and_tree_then_initramfs_and_both_argument_lists() {
        let mut kernel = vec![0u8; 0x40];
        kernel[0x24..0x28].copy_from_slice(&0x016f_2818u32.to_le_bytes());
        let linux = Linux {
            kernel: &kernel,
            tree: b"\xd0\x0d\xfe\xed tree",
            initramfs: b"cpio",
            bootargs: Some("rdinit=/init"),
        };
        let image = BootImage::parse(&image(&linux, &klte()).unwrap()).unwrap();
        assert_eq!(image.kernel.len(), 0x40 + 9);
        assert_eq!(&image.kernel[0x40..], b"\xd0\x0d\xfe\xed tree");
        assert_eq!(image.ramdisk, b"cpio");
        assert_eq!(image.cmdline, "rdinit=/init msm.allow_vram_carveout=1");
        assert_eq!(
            (
                image.layout.kernel_offset,
                image.layout.ramdisk_offset,
                image.layout.tags_offset
            ),
            (0x8000, 0x0200_0000, 0x01e0_0000)
        );
    }

    /// A zImage of `size` bytes whose kernel unpacks to `unpacked` bytes.
    fn zimage(size: u32, unpacked: u32) -> Vec<u8> {
        let mut kernel = vec![0u8; 0x80];
        let mut put =
            |at: usize, value: u32| kernel[at..at + 4].copy_from_slice(&value.to_le_bytes());
        put(0x24, 0x016f_2818);
        put(0x2c, size);
        put(0x34, 0x4545_4545);
        put(0x38, 0x40);
        put(0x44, 0x5a53_4c4b);
        put(0x48, 0x60);
        put(0x4c, 0x4_0000);
        put(0x50, 0x8000);
        put(0x54, 0x1_0000);
        put(0x60, unpacked);
        kernel
    }

    #[test]
    fn a_kernel_that_would_unpack_over_the_device_tree_is_refused() {
        let linux = |kernel| Linux {
            kernel,
            tree: b"\xd0\x0d\xfe\xed",
            initramfs: b"cpio",
            bootargs: None,
        };
        // The Galaxy S5's two v7.4 kernels: 24.8 MiB unpacked with a 6.5 MiB
        // zImage ends above lk2nd's 30 MiB, 19.3 MiB with 5.2 MiB below it.
        let large = zimage(6_815_744, 26_005_880);
        assert_eq!(
            image(&linux(&large), &klte()).unwrap_err().code,
            Code::TooLarge
        );
        let small = zimage(5_452_595, 20_245_176);
        assert!(image(&linux(&small), &klte()).is_ok());
        assert_eq!(zimage_top(&[0u8; 0x40]), None);
    }

    /// A PIT with one entry, as Samsung's download mode sends it.
    fn pit(name: &str, binary: u32, device: u32, blocks: u32) -> Vec<u8> {
        let mut pit = vec![0u8; samsung_pit::HEADER + samsung_pit::ENTRY];
        pit[0..4].copy_from_slice(&samsung_pit::MAGIC.to_le_bytes());
        pit[4..8].copy_from_slice(&1u32.to_le_bytes());
        let e = &mut pit[samsung_pit::HEADER..];
        e[0..4].copy_from_slice(&binary.to_le_bytes());
        e[4..8].copy_from_slice(&device.to_le_bytes());
        e[8..12].copy_from_slice(&20u32.to_le_bytes());
        e[24..28].copy_from_slice(&blocks.to_le_bytes());
        e[36..36 + name.len()].copy_from_slice(name.as_bytes());
        pit
    }

    #[test]
    fn lk2nd_goes_into_an_application_processors_boot_it_fits() {
        let entry = boot_entry("lk2nd", &pit("BOOT", 0, samsung_pit::DEVICE_MMC, 0x5000), 329744).unwrap();
        assert_eq!(entry.identifier, 20);
        let refused = |pit: Vec<u8>| boot_entry("lk2nd", &pit, 329744).unwrap_err().code;
        assert_eq!(refused(pit("RECOVERY", 0, 2, 0x5000)), Code::Unsupported);
        assert_eq!(refused(pit("BOOT", 1, 2, 0x5000)), Code::Unsupported);
        assert_eq!(refused(pit("BOOT", 0, 2, 600)), Code::TooLarge);
        assert_eq!(refused(pit("BOOT", 0, 0, 0x5000)), Code::Unsupported);
        assert_eq!(refused(vec![0; 64]), Code::Format);
    }

    #[test]
    fn uboot_names_its_board_by_product() {
        assert_eq!(
            uboot_compatible("samsung-zeroflte").as_deref(),
            Some("samsung,zeroflte")
        );
        assert_eq!(
            uboot_compatible("amazon-onyx").as_deref(),
            Some("amazon,onyx")
        );
        assert_eq!(uboot_compatible("samsung-"), None);
        assert_eq!(uboot_compatible("-zeroflte"), None);
        assert_eq!(uboot_compatible("sandbox"), None);
    }

    #[test]
    fn a_galaxy_s6_boot_partition_on_ufs_takes_uboot() {
        let pit = pit("BOOT", 0, samsung_pit::DEVICE_UFS, 7168);
        assert!(boot_entry("U-Boot", &pit, 589_000).is_ok());
        let error = boot_entry("U-Boot", &pit, 29_360_129).unwrap_err();
        assert_eq!(error.code, Code::TooLarge);
        assert!(error.to_string().contains("U-Boot"));
    }

    #[test]
    fn ids_look_like_ecids_and_hide_the_serial() {
        let id = id_of("8a9bd7b3");
        assert_eq!(id.len(), 12);
        assert!(!id.contains("8a9bd7b3"));
        assert_eq!(id, id_of("8a9bd7b3"));
        assert_ne!(id, id_of("8a9bd7b4"));
    }
}
