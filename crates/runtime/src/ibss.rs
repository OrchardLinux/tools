//! The `ibss` boot route, DFU mode to m1n1, in the order it happens: gaster
//! enters the boot ROM, Apple's own iBSS (and iBEC, where the chip loads
//! one) is sent with the open patcher's changes, and that patched iBoot
//! takes m1n1 as its restore kernel. The sequence is remote_boot's
//! (`HoolockLinux/remote_boot@e254a58`, `remoteboot.sh`).
//!
//! Everything is made before the device is touched, except the firmware's
//! keys where they are not in the cache yet: those the device itself
//! unwraps once gaster is in.
use crate::exec::Executor;
use orchard_boards::catalog::{Board, Catalog};
use orchard_boards::data::loaders;
use orchard_boards::firmware_build::Boot;
use orchard_boards::{boot_firmware, pack};
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use orchard_device::host::Connect;
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_flow::Event;
use orchard_usb::dfu::Pwned;
use orchard_usb::{Host, Mode, Sent};
use std::path::Path;
use std::time::{Duration, Instant};

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::NotFound, message.into())
}

fn acknowledged(sent: Sent, command: &str) -> Result<()> {
    match sent {
        Sent::Acknowledged => Ok(()),
        Sent::Unconfirmed => Err(Error::new(Code::Usb, format!("recovery {command} was not acknowledged"))),
    }
}

/// Takes the session's device, a `board` in DFU mode, into what `image`
/// makes of m1n1's Mach-O build: m1n1 as it is, or with a system behind it
/// that it starts at once. What it started then shows up on USB. `keys` is
/// a firmware key file to use instead of the cache and the device.
pub fn start(executor: &Executor, session: &mut Session<Host>, board: &str, keys: Option<&Path>, image: impl FnOnce(&[u8]) -> Result<Vec<u8>>) -> Result<()> {
    start_with(executor, session, board, keys, Kernel::M1n1(Box::new(image)), None)
}

/// Experimental, not offered to users: the same route, with Apple's update
/// ramdisk and restore kernel from the board's firmware in place of m1n1
/// (orchard_boards::ramdisk). What started shows up on USB as Apple's
/// restore mode; the ramdisk's restore daemon then waits for a computer and
/// changes nothing on its own.
/// `im4m`: the manifest to sign with in place of the chip's pinned one,
/// such as the device's own boot ticket from its Preboot volume
/// (`…/System/Library/Caches/apticket.der`), so that the boot is measured as
/// one of that device.
/// `ipsw`: another firmware's URL for the ramdisk and kernel (the patched
/// iBoot stays the board's).
pub fn start_ramdisk(executor: &Executor, session: &mut Session<Host>, board: &str, keys: Option<&Path>, program: Option<&orchard_boards::ramdisk::Program>, im4m: Option<&Path>, ipsw: Option<&str>) -> Result<()> {
    start_with(executor, session, board, keys, Kernel::AppleRamdisk(program, ipsw), im4m)
}

/// What a caller makes of the published m1n1 Mach-O.
type Image<'a> = Box<dyn FnOnce(&[u8]) -> Result<Vec<u8>> + 'a>;

/// What the patched iBoot starts.
enum Kernel<'a> {
    /// m1n1's Mach-O build, as the closure makes it of the published one.
    M1n1(Image<'a>),
    /// Apple's update ramdisk and restore kernel, with our program in it
    /// where one is given.
    AppleRamdisk(Option<&'a orchard_boards::ramdisk::Program<'a>>, Option<&'a str>),
}

/// What the patched iBoot is sent after it shows up in recovery mode.
enum Payload {
    M1n1(pack::Restore),
    /// Apple's components, the firmware iBoot loads, and the patched iBSS
    /// again as an IMG4 of type `ibec`: on chips where Apple's iBEC is the
    /// same image, the type is what makes it act as the iBEC, whose restore
    /// boot arguments name the ramdisk.
    AppleRamdisk(orchard_boards::ramdisk::RamdiskBoot, Vec<(String, Vec<u8>)>, Option<Vec<u8>>),
}

fn start_with(executor: &Executor, session: &mut Session<Host>, board: &str, keys: Option<&Path>, kernel: Kernel<'_>, im4m: Option<&Path>) -> Result<()> {
    let mut lines: Vec<String> = Vec::new();
    let mut say = |message: &str| {
        eprintln!("{} ibss: {message}", crate::install::stamp());
        lines.push(message.to_owned());
        let _ = executor.events().send(Event::StartLog(lines.clone()));
    };

    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(board)?;
    let chip = catalog.chip(board.chip)?;
    let store = Store::open(Some(executor.cache()))?;
    let (image, program, ramdisk_ipsw) = match kernel {
        Kernel::M1n1(image) => (Some(image), None, None),
        Kernel::AppleRamdisk(program, ipsw) => (None, program, ipsw),
    };
    if chip.image_format == "img3" {
        let Some(image) = image else {
            return Err(Error::new(Code::Unsupported, "Apple's ramdisk is started on the 64-bit chips only"));
        };
        return start_arm(session, &catalog, &board, &store, keys, image, &mut say);
    }
    let two_stage = pack::two_stage(&chip);

    let (m1n1, stub) = match image {
        Some(image) => {
            say("Preparing m1n1");
            let record = loaders::resolve(&store)?;
            let m1n1 = image(&loaders::file(&store, &record, "m1n1", "m1n1-idevice.macho")?)?;
            let stub = if two_stage { loaders::file(&store, &record, "m1n1", "monitor-stub.macho")? } else { Vec::new() };
            (Some(m1n1), stub)
        }
        None => (None, Vec::new()),
    };

    say("Preparing the patched iBoot");
    let plan = boot_firmware::Plan::new(&catalog, &board, Some("iboot"))?;
    let mut firmware = plan.prepare(&board, &store, &Boot { chain: Some("iboot"), keys, im4m })?;
    if let Some(m1n1) = &m1n1 {
        firmware.check_restore(m1n1, two_stage.then_some(&stub[..]))?;
    }
    firmware.check_acquisition()?;
    // Fetched before the device is touched: the ramdisk alone is about
    // 180 MiB, from the cache after the first time.
    let apple = match m1n1 {
        Some(_) => None,
        None => {
            say("Fetching Apple's update ramdisk and restore kernel");
            Some(match ramdisk_ipsw {
                Some(url) => orchard_boards::ramdisk::fetch_url(&store, &board, url)?,
                None => orchard_boards::ramdisk::fetch(&store, &board, plan.firmware())?,
            })
        }
    };
    // Experimental (ORCHARD_RAMDISK_KERNEL_IM4P, a file): that kernel
    // container in place of the firmware's own.
    let apple = match (apple, std::env::var_os("ORCHARD_RAMDISK_KERNEL_IM4P")) {
        (Some(mut components), Some(path)) => {
            components[3] = std::fs::read(&path).map_err(|e| fail(format!("{}: {e}", path.to_string_lossy())))?;
            say("Taking the kernel from ORCHARD_RAMDISK_KERNEL_IM4P");
            Some(components)
        }
        (apple, _) => apple,
    };
    let sent = |images: &boot_firmware::Images| -> Result<Payload> {
        match (&m1n1, &apple) {
            (Some(m1n1), _) => Ok(Payload::M1n1(pack::restore(&chip, images, m1n1, &stub)?)),
            (None, Some(apple)) => {
                let boot = orchard_boards::ramdisk::wrap(apple, pack::file(images, "im4m.der")?, program)?;
                // The firmware iBoot loads on iOS goes along, as with m1n1.
                // What a restore's own manifest names where it names any;
                // else the board data's, as with m1n1.
                let loaded = match boot.firmware.is_empty() {
                    false => boot.firmware.clone(),
                    true => images.iter().filter_map(|(name, bytes)| Some((boot_firmware::loaded_name(name)?.to_owned(), bytes.clone()))).collect(),
                };
                // Where the chip loads only the iBSS, it goes again as the iBEC.
                let ibec = match two_stage {
                    true => None,
                    false => Some(orchard_formats::img4::wrap(b"ibec", &ramdisk_boot_args(pack::file(images, "ibss.raw")?), pack::file(images, "im4m.der")?).map_err(Error::from)?),
                };
                Ok(Payload::AppleRamdisk(boot, loaded, ibec))
            }
            (None, None) => unreachable!("one of the two is prepared"),
        }
    };

    // Experimental: everything the boot sends is made and checked, and
    // nothing is sent (a board-entered chip, whose keys are in the board data).
    if std::env::var_os("ORCHARD_RAMDISK_PREPARE_ONLY").is_some() && !firmware.needs_device() {
        let images = firmware.finish(&store)?;
        if let Payload::AppleRamdisk(boot, loaded, ibec) = sent(&images)? {
            say(&format!(
                "Prepared, nothing sent: device tree {} bytes, ramdisk {}, trust cache {}, kernel {}, firmware files {:?}, the iBSS names a ramdisk with a serial console: {}, the iBSS again as iBEC: {}",
                boot.devicetree.len(), boot.ramdisk.len(), boot.trustcache.len(), boot.kernelcache.len(), loaded.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
                pack::file(&images, "ibss.raw")?.windows(15).any(|w| w == b"rd=md0 serial=3"),
                match &ibec { Some(ibec) => format!("{} bytes, restore boot arguments {}", ibec.len(), if ibec.windows(9).any(|w| w == b" wdt=-1\0\0") { "replaced" } else { "NOT found" }), None => "no (two stages)".to_owned() },
            ));
        }
        return Err(fail("prepared only (ORCHARD_RAMDISK_PREPARE_ONLY)"));
    }
    if session.check()?.mode != Mode::Dfu {
        return Err(fail("the device is no longer in DFU mode"));
    }
    // From here to m1n1 the run log has what USB shows whenever it changes:
    // gaster and the uploads say nothing about where the device went.
    let _usb = crate::chain::UsbWatch::start();
    // Where gaster cannot enter the boot ROM, a board the device is plugged
    // into has: the route starts from its mark.
    let board_entered = !chip.entry.is_empty();
    let pwned = match (session.device().identity.pwned.as_deref(), board_entered) {
        (Some(mark), true) if mark == chip.entry => true,
        (None, true) => return Err(fail(format!("the boot ROM of this chip is entered by a {} board, not by a tool of ours", chip.entry)).hint(format!("plug the device into the board and let it run; `orchard devices` then shows {} under Pwned", chip.entry))),
        (None, false) => false,
        (Some("gaster"), false) => true,
        (Some(other), _) => return Err(fail(format!("the boot ROM was entered by {other}; put the device in DFU mode again"))),
    };
    let needs_keys = firmware.needs_device();
    if board_entered {
        if needs_keys {
            return Err(fail("the firmware's keys are not in the board data, and no tool of ours reads them from this chip").hint("give them with --keys FILE"));
        }
        let images = firmware.finish(&store)?;
        let restore = sent(&images)?;
        // usbliter8 takes the iBSS as it is, without a wrapper, and starts it
        // (Project Cascadia `devices/a12/boot/boot-device.py`).
        say("Starting the patched iBSS on the entered boot ROM");
        let mut dfu = session.dfu()?;
        dfu.start_pwned(Pwned::Usbliter8, pack::file(&images, "ibss.raw")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        drop(dfu);
        return send_kernel(session, &restore, &mut say);
    }
    let worker = (!pwned || needs_keys).then(|| Host.gaster_worker(&store)).transpose()?;
    let worker = || worker.as_ref().expect("the worker is fetched when it is needed");

    // The session runs gaster with its lock and finds the boot ROM again,
    // with gaster's mark.
    if !pwned {
        say("Entering the boot ROM with gaster");
        // The USB port reset (Linux), by gaster's lines in the run log:
        // each time it looks for the device and does not find it again.
        let reset_off = crate::flags::port_reset().is_some_and(|w| w.is_zero());
        let replug = orchard_cache::runlog::path().filter(|_| !reset_off).and_then(|log| {
            let control = crate::replug::port_control(&session.device().location, std::path::Path::new("/sys/bus/usb/devices"))?;
            let from = std::fs::metadata(log).map_or(0, |m| m.len());
            Some(crate::replug::Watcher::start_gaster(log.to_owned(), from, control))
        });
        let entered = crate::busy::around("gaster", || session.gaster(None, worker()));
        if let Some(replug) = replug {
            replug.finish();
        }
        entered?;
    }
    if needs_keys {
        say("Unwrapping the firmware keys on the device");
        firmware.acquire(|bags| session.gaster(Some(bags), worker()))?;
    }
    let images = firmware.finish(&store)?;
    let restore = sent(&images)?;

    fresh_dfu_after_gaster(session, &mut say)?;

    say("Sending the patched iBSS");
    let mut dfu = session.dfu()?;
    dfu.send(pack::file(&images, "ibss.img4")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    drop(dfu);

    if two_stage {
        // The iBSS shows up in DFU mode again, without the boot ROM's mark,
        // and takes the iBEC as an ordinary upload.
        say("Waiting for the iBSS");
        if let Some(mark) = &session.wait_again(Duration::from_secs(30))?.identity.pwned {
            return Err(fail(format!("the boot ROM is back (marked {mark}); the iBSS did not start")));
        }
        say("Sending the patched iBEC");
        let mut dfu = session.dfu()?;
        dfu.send(pack::file(&images, "ibec.img4")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        drop(dfu);
    }

    send_kernel(session, &restore, &mut say)
}

/// iBoot builds the kernel's boot arguments for a ramdisk from fixed
/// strings (`rd=md0`, ` -progress`, ` -restore`). For the experimental
/// ramdisk boot ` -progress` becomes ` serial=3`, so that the kernel writes
/// its log to the serial console (the usbliter8 board passes it through),
/// and ` -restore` becomes ` wdt=-1`: with `-restore` the NVMe driver
/// starts in its restore mode and publishes the storage with 0 bytes
/// ("disk0: media is not formatted", J71b, 2026-12-03), and the watchdog
/// stays off as in Legacy iOS Kit's ramdisk boot, which leaves out
/// `-restore` from A9 on.
fn ramdisk_boot_args(iboot: &[u8]) -> Vec<u8> {
    let mut out = iboot.to_vec();
    for (from, to) in [(&b" -progress\0"[..], &b" serial=3\0\0"[..]), (b" -restore\0", b" wdt=-1\0\0\0")] {
        if let Some(at) = out.windows(from.len()).position(|w| w == from) {
            out[at..at + to.len()].copy_from_slice(to);
        }
    }
    out
}

fn send_kernel(session: &mut Session<Host>, sent: &Payload, say: &mut dyn FnMut(&str)) -> Result<()> {
    match sent {
        Payload::M1n1(restore) => restore_kernel(session, restore, say),
        Payload::AppleRamdisk(boot, loaded, ibec) => apple_ramdisk(session, boot, loaded, ibec.as_deref(), say),
    }
}

/// gaster leaves the boot ROM mid-transfer; the iBSS needs a fresh DFU
/// session. CLRSTATUS ends the old one: on macOS it is answered and a USB
/// reset starts the new session; on Linux the boot ROM leaves USB before the
/// answer, which shows as a disconnect, and comes back by itself in a new,
/// idle session (gaster's mark stays). Sending CLRSTATUS to that new session
/// would start it over again, so it is sent once. The boot ROM can also take
/// several connections before the host addresses it, so opening it is
/// retried for up to thirty seconds (ORCHARD_GASTER_RECONNECT_SECONDS).
fn fresh_dfu_after_gaster(session: &mut Session<Host>, say: &mut dyn FnMut(&str)) -> Result<()> {
    let start = Instant::now();
    let deadline = start + crate::flags::gaster_reconnect();
    let mut waited = false;
    loop {
        let error = match session.dfu() {
            Ok(mut dfu) => match dfu.clear_status(session.timeout(Duration::from_secs(10))?) {
                Ok(()) => {
                    dfu.reset().map_err(usb::error)?;
                    break;
                }
                Err(e) if e.kind == orchard_usb::Kind::Disconnected => {
                    say("The boot ROM started a new DFU session");
                    break;
                }
                Err(e) => return Err(usb::error(e)),
            },
            Err(e) => e,
        };
        if Instant::now() >= deadline {
            return Err(error);
        }
        if !waited {
            say("The boot ROM is connecting again; waiting for it");
            waited = true;
        }
        std::thread::sleep(Duration::from_millis(250));
        wait_marked(session, deadline, "while it connected again")?;
    }
    // The old connection is gone at once; the new one follows within a
    // fraction of a second, given the same wait again.
    std::thread::sleep(Duration::from_millis(250));
    wait_marked(session, Instant::now() + crate::flags::gaster_reconnect(), "after its new DFU session")?;
    if waited {
        say(&format!("The boot ROM is back after {:.1} s", start.elapsed().as_secs_f64()));
    }
    Ok(())
}

/// Waits until `deadline` for the boot ROM in DFU mode, with gaster's mark.
fn wait_marked(session: &mut Session<Host>, deadline: Instant, when: &str) -> Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    if session.wait_for(Mode::Dfu, left)?.identity.pwned.as_deref() != Some("gaster") {
        return Err(fail(format!("the boot ROM lost gaster's mark {when}")));
    }
    Ok(())
}

/// Waits for the patched iBoot in recovery mode and opens it.
fn open_recovery(session: &mut Session<Host>, say: &mut dyn FnMut(&str)) -> Result<Box<dyn orchard_device::host::RecoveryMode>> {
    say("Waiting for the patched iBoot");
    session.wait_for(Mode::Recovery, Duration::from_secs(60))?;
    // Recovery mode can show up before the system lets go of the device.
    let opening = Instant::now() + session.timeout(Duration::from_secs(10))?;
    loop {
        match session.recovery() {
            Ok(recovery) => return Ok(recovery),
            Err(e) if e.code == Code::Usb && Instant::now() < opening => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(e),
        }
    }
}

/// The patched iBoot shows up in recovery mode and takes the device tree,
/// the trust cache, the firmware it loads on iOS (such as SmartIO's) and m1n1
/// as its restore kernel.
fn restore_kernel(session: &mut Session<Host>, restore: &pack::Restore, say: &mut dyn FnMut(&str)) -> Result<()> {
    let mut recovery = open_recovery(session, say)?;

    say("Sending the device tree");
    recovery.send(&restore.devicetree, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    acknowledged(recovery.command("devicetree", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "devicetree")?;
    say("Sending the trust cache");
    recovery.send(&restore.trustcache, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    acknowledged(recovery.command("firmware", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "firmware")?;
    // As iBoot loads them on iOS (`IsLoadedByiBoot`), each as the trust cache.
    for (name, image) in &restore.firmware {
        say(&format!("Sending the {name} firmware"));
        recovery.send(image, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        acknowledged(recovery.command("firmware", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "firmware")?;
    }
    say("Sending m1n1");
    recovery.send(&restore.kernelcache, session.timeout(Duration::from_secs(120))?).map_err(usb::error)?;
    say("Starting m1n1");
    // iBoot is gone once m1n1 runs: only what shows up on USB confirms the start.
    recovery.command("bootx", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    Ok(())
}

/// The patched iBoot takes Apple's restore components as in a real restore
/// (idevicerestore's order): device tree, ramdisk, the ramdisk's trust cache,
/// the firmware iBoot loads on iOS, then the restore kernel.
fn apple_ramdisk(session: &mut Session<Host>, boot: &orchard_boards::ramdisk::RamdiskBoot, loaded: &[(String, Vec<u8>)], ibec: Option<&[u8]>, say: &mut dyn FnMut(&str)) -> Result<()> {
    let mut recovery = open_recovery(session, say)?;
    if let Some(ibec) = ibec {
        // As idevicerestore loads an iBEC from recovery mode: the upload,
        // then `go`; the iBEC shows up in recovery mode again.
        say("Sending the patched iBSS again as the iBEC");
        recovery.send(ibec, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        recovery.command("go", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
        drop(recovery);
        say("Waiting for the iBEC");
        session.wait_again(Duration::from_secs(30))?;
        recovery = open_recovery(session, say)?;
    }
    // Experimental (ORCHARD_RAMDISK_RECOVERY_HOOK, a shell command): run
    // while iBoot waits in recovery mode and nothing of ours holds the
    // device, such as a tool that reads the nonces iBoot shows there.
    if let Some(hook) = std::env::var_os("ORCHARD_RAMDISK_RECOVERY_HOOK") {
        drop(recovery);
        say("Running the recovery-mode hook");
        let status = std::process::Command::new("/bin/sh").arg("-c").arg(&hook).status();
        say(&format!("The hook ended: {status:?}"));
        recovery = open_recovery(session, say)?;
    }
    say("Sending Apple's device tree");
    recovery.send(&boot.devicetree, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    acknowledged(recovery.command("devicetree", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "devicetree")?;
    say("Sending Apple's update ramdisk");
    recovery.send(&boot.ramdisk, session.timeout(Duration::from_secs(300))?).map_err(usb::error)?;
    acknowledged(recovery.command("ramdisk", session.timeout(Duration::from_secs(30))?).map_err(usb::error)?, "ramdisk")?;
    say("Sending the ramdisk's trust cache");
    recovery.send(&boot.trustcache, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    acknowledged(recovery.command("firmware", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "firmware")?;
    for (name, image) in loaded {
        say(&format!("Sending the {name} firmware"));
        recovery.send(image, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        acknowledged(recovery.command("firmware", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "firmware")?;
    }
    say("Sending Apple's restore kernel");
    recovery.send(&boot.kernelcache, session.timeout(Duration::from_secs(120))?).map_err(usb::error)?;
    say("Starting Apple's restore kernel");
    // As with m1n1, iBoot is gone once the kernel runs: what shows up on
    // USB next (Apple's restore mode) confirms the start.
    recovery.command("bootx", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    Ok(())
}

/// The same route on the 32-bit chips (A5 to A6X), where no tool of ours
/// enters the boot ROM: the device is in DFU mode with a boot ROM that
/// checkm8 from a Pico entered (it shows `PWND:[checkm8]`), or in kDFU
/// mode, where a patched iBSS started from a jailbroken iOS already runs.
///
/// From the entered boot ROM the patched iBSS is started and takes the
/// patched iBEC encrypted, as the firmware's own is; after kDFU the device's
/// key is off and the iBEC goes unencrypted. The iBEC then takes Apple's
/// device tree and m1n1's 32-bit build as its kernel, and `bootx` (Project
/// Cascadia `devices/a5/tools/flash.sh` and `docs/research/boot-strategy.md`,
/// `091d441`).
fn start_arm(
    session: &mut Session<Host>,
    catalog: &Catalog,
    board: &Board,
    store: &Store,
    keys: Option<&Path>,
    image: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    say("Preparing m1n1");
    // Orchard's published 32-bit m1n1, where the build that is current has
    // one; else the caller brings it.
    let published = loaders::resolve(store).and_then(|record| loaders::file(store, &record, "m1n1", "m1n1-armv7.macho")).unwrap_or_default();
    let m1n1 = image(&published)?;
    if !orchard_formats::m1n1::is_macho_arm(&m1n1) {
        return Err(Error::new(Code::NotFound, "Orchard's current build publishes no 32-bit m1n1 for this board").hint("give one with --m1n1 FILE (m1n1-armv7.macho), or update: orchard data update"));
    }
    let kernel = orchard_formats::m1n1::kernel_image_arm(&m1n1).map_err(|e| Error::new(Code::Format, e.to_string()))?;

    say("Preparing the patched iBoot");
    let plan = boot_firmware::Plan::new(catalog, board, Some("iboot"))?;
    let firmware = plan.prepare(board, store, &Boot { chain: Some("iboot"), keys, im4m: None })?;
    if firmware.needs_device() {
        return Err(Error::new(Code::NotFound, "the firmware's keys are not in the board data, and no tool of ours reads them from this chip").hint("give them with --keys FILE"));
    }
    let images = firmware.finish(store)?;
    // Decrypted where its key is known; from kDFU (no boot ROM mark) it has
    // to be, since iOS turned the device's key off.
    let (devicetree, plain) = plan.img3_devicetree(board, store, keys)?;
    if !plain && session.device().identity.pwned.is_none() {
        return Err(Error::new(Code::NotFound, "the board data has no key for Apple's device tree, which the iBEC takes only decrypted after kDFU").hint("give it with --keys FILE, or start from a boot ROM that checkm8 from a Pico entered"));
    }

    let mut recovery = into_ibec(session, &images, say)?;
    say("Sending the device tree");
    recovery.send(&devicetree, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    acknowledged(recovery.command("devicetree", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "devicetree")?;
    say("Sending m1n1");
    recovery.send(&kernel, session.timeout(Duration::from_secs(120))?).map_err(usb::error)?;
    say("Starting m1n1");
    recovery.command("bootx", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    Ok(())
}

/// On a 32-bit board: starts the patched iBSS and sends the patched iBEC of
/// `images`, then returns the iBEC in recovery mode. From a boot ROM that
/// checkm8 from a Pico entered, the iBSS is started and the iBEC goes
/// encrypted as the firmware's own is; in kDFU the iBSS runs already and
/// the device's key is off, so the iBEC goes unencrypted. The pauses are
/// Project Cascadia's (`devices/a5/tools/flash.sh`).
pub(crate) fn into_ibec(session: &mut Session<Host>, images: &boot_firmware::Images, say: &mut dyn FnMut(&str)) -> Result<Box<dyn orchard_device::host::RecoveryMode>> {
    if session.check()?.mode != Mode::Dfu {
        return Err(fail("the device is no longer in DFU mode"));
    }
    let kdfu = session.device().identity.pwned.is_none();
    match session.device().identity.pwned.clone().as_deref() {
        Some("checkm8") => {
            say("Starting the patched iBSS on the entered boot ROM");
            let mut dfu = session.dfu()?;
            dfu.start_pwned(Pwned::Checkm8, pack::file(images, "ibss.raw")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
            drop(dfu);
            std::thread::sleep(Duration::from_secs(2));
            say("Waiting for the iBSS");
            if let Some(mark) = &session.wait_again(Duration::from_secs(30))?.identity.pwned {
                return Err(fail(format!("the boot ROM is back (marked {mark}); the iBSS did not start")));
            }
            say("Sending the patched iBEC");
            let mut dfu = session.dfu()?;
            dfu.send(pack::file(images, "ibec.encrypted.img3")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        }
        // DFU mode without a mark: kDFU, where the iBSS runs already. An
        // untouched boot ROM looks the same and refuses the upload.
        None => {
            say("Sending the patched iBEC to the iBSS (kDFU)");
            let mut dfu = session.dfu()?;
            dfu.send(pack::file(images, "ibec.plain.img3")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        }
        Some(other) => return Err(fail(format!("the boot ROM was entered by {other}, which this route does not start from"))),
    }
    std::thread::sleep(Duration::from_secs(1));
    say("Waiting for the patched iBEC");
    match session.wait_for(Mode::Recovery, Duration::from_secs(60)) {
        // What took the upload was a boot ROM nothing entered, not kDFU.
        Err(e) if kdfu && e.code == Code::Timeout => {
            return Err(fail("the patched iBEC did not start: in DFU mode without a mark, only the iBSS of kDFU takes it").hint(
                "enter kDFU from the device's jailbroken iOS, or let checkm8 from a Pico enter the boot ROM (`orchard devices` then shows checkm8 under Pwned)",
            ))
        }
        other => other?,
    };
    let opening = Instant::now() + session.timeout(Duration::from_secs(10))?;
    loop {
        match session.recovery() {
            Ok(recovery) => return Ok(recovery),
            Err(e) if e.code == Code::Usb && Instant::now() < opening => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(e),
        }
    }
}
