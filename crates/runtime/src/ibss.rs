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
use orchard_boards::catalog::{Board, Catalog, Chip};
use orchard_boards::data::loaders;
use orchard_boards::firmware_build::Boot;
use orchard_boards::{boot_firmware, pack};
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use orchard_device::host::{Connect, DfuMode};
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
    crate::bench::say_device(board, session.device());
    let mut lines: Vec<String> = Vec::new();
    let mut say = |message: &str| {
        orchard_cache::note!("{} ibss: {message}", crate::install::stamp());
        orchard_cache::runlog::shown("orchard", &format!("ibss: {message}"));
        lines.push(message.to_owned());
        let _ = executor.events().send(Event::StartLog("gaster and the patched iBSS".into(), lines.clone()));
    };

    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(board)?;
    let chip = catalog.board_chip(&board)?;
    let store = Store::open(Some(executor.cache()))?;
    let (image, program, ramdisk_ipsw) = match kernel {
        Kernel::M1n1(image) => (Some(image), None, None),
        Kernel::AppleRamdisk(program, ipsw) => (None, program, ipsw),
    };
    if chip.image_format == "img3" {
        let Some(image) = image else {
            // For a test: a folder that holds the three IMG3 files, already
            // unencrypted, in place of the board's own restore system.
            let from = match (std::env::var_os("ORCHARD_ARM_RAMDISK_DIR"), program) {
                (Some(_), Some(_)) => return Err(Error::new(Code::InvalidInput, "ORCHARD_ARM_RAMDISK_DIR names a ramdisk that has its program already")),
                (Some(folder), None) => Restore32From::Folder(folder.into()),
                (None, Some(program)) => Restore32From::Firmware(program),
                (None, None) => return Err(Error::new(Code::Unsupported, "on a 32-bit chip Apple's ramdisk is started with our program in it only")),
            };
            return start_arm_ramdisk(session, &catalog, &board, &store, keys, from, &mut say);
        };
        // The m1n1 of the release the run has (the system's own), else
        // Orchard's published build for the board.
        let release = if executor.has_index() { crate::chain::release_m1n1_armv7(executor, &board.name)? } else { None };
        return start_arm(session, &catalog, &board, &chip, &store, keys, release, image, &mut say);
    }
    let two_stage = pack::two_stage(&chip);

    let (m1n1, stub) = match image {
        Some(image) => {
            say("Preparing m1n1");
            // The chosen Orchard's m1n1, as every other route starts it.
            let m1n1 = image(&std::fs::read(executor.orchard_file("m1n1-idevice.macho")?)?)?;
            let stub = if two_stage { std::fs::read(executor.orchard_file("monitor-stub.macho")?)? } else { Vec::new() };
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
    let trust_im4m = match apple {
        Some(_) => boot_firmware::trust_cache_manifest(board.chip, &store)?,
        None => None,
    };
    let sent = |images: &boot_firmware::Images| -> Result<Payload> {
        match (&m1n1, &apple) {
            (Some(m1n1), _) => Ok(Payload::M1n1(pack::restore(&chip, images, m1n1, &stub)?)),
            (None, Some(apple)) => {
                let boot = orchard_boards::ramdisk::wrap(apple, pack::file(images, "im4m.der")?, trust_im4m.as_deref(), program)?;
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
                    false => Some(orchard_formats::img4::wrap(b"ibec", &ramdisk_boot_args(pack::file(images, "ibss.raw")?, false), pack::file(images, "im4m.der")?).map_err(Error::from)?),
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
    crate::bench::say_usb_path(&session.device().location);
    crate::usb_node::old_scheme(&session.device().location);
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
    // Our iBSS runs already, left by a start whose USB connection was lost
    // after it: it takes the iBEC.
    let running = two_stage && !board_entered && !needs_keys && ibss_runs(&session.device().identity);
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
        let started = dfu.start_pwned(Pwned::Usbliter8, pack::file(&images, "ibss.raw")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error);
        drop(dfu);
        // As after the plain upload below: the iBSS can start while the
        // request that starts it goes unanswered (a Mac's 0xe00002ed).
        if let Err(e) = started {
            say(&format!("The start was not confirmed ({}); looking whether the iBSS runs", e.message));
            if !runs_after_unconfirmed(session, false) {
                return Err(e);
            }
            say("The iBSS runs: going on");
        }
        return send_kernel(session, &restore, &mut say);
    }
    let worker = (!running && (!pwned || needs_keys)).then(|| Host.gaster_worker(&store)).transpose()?;
    let worker = || worker.as_ref().expect("the worker is fetched when it is needed");

    // The session runs gaster with its lock and finds the boot ROM again,
    // with gaster's mark.
    if !pwned && !running {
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

    let unconfirmed = match running {
        true => {
            say("The iBSS runs already: going on with it");
            false
        }
        false => send_ibss(session, pack::file(&images, "ibss.img4")?, two_stage, &mut say)?,
    };

    if two_stage {
        // The iBSS shows up in DFU mode again, without the boot ROM's mark,
        // and takes the iBEC as an ordinary upload.
        let back = match running {
            true => session.device(),
            false => {
                say("Waiting for the iBSS");
                back_or_replugged(executor, session, unconfirmed)?
            }
        };
        if let Some(mark) = &back.identity.pwned {
            return Err(fail(format!("the boot ROM is back (marked {mark}); the iBSS did not start")));
        }
        say("Sending the patched iBEC");
        let mut dfu = session.dfu()?;
        // For Apple's ramdisk the iBEC builds the kernel's boot arguments:
        // the same replacements as where the iBSS goes again as the iBEC.
        let ibec = pack::file(&images, "ibec.img4")?;
        let ibec = match apple.is_some() {
            // The wrapper holds the iBEC as it is, and the replacements keep
            // every length: they are made in place.
            true => {
                let restore_mode = RESTORE_MODE.contains(&chip.soc.as_str());
                let with = ramdisk_boot_args(ibec, restore_mode);
                if !restore_mode && !with.windows(9).any(|w| w == b" wdt=-1\0\0") {
                    say("The iBEC's restore boot arguments were not found: the storage may show up empty");
                }
                with
            }
            false => ibec.to_vec(),
        };
        dfu.send(&ibec, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
        drop(dfu);
    }

    send_kernel(session, &restore, &mut say)
}

/// The device in DFU mode again after the iBSS's upload. It can stay off USB
/// until its cable is plugged in again (j71, 2026-12-30): said after a while,
/// with the time to do it.
fn back_or_replugged<'a>(executor: &Executor, session: &'a mut Session<Host>, unconfirmed: bool) -> Result<&'a orchard_usb::Device> {
    use orchard_flow::Event;
    let first = match unconfirmed {
        true => session.wait_for(Mode::Dfu, crate::chain::STALLED).map(drop),
        false => session.wait_again(crate::chain::STALLED).map(drop),
    };
    match first {
        Err(e) if e.code == Code::Timeout => {
            let _ = executor.events().send(Event::BootStalled);
            let back = session.wait_for(Mode::Dfu, crate::chain::REPLUG_WAIT).map(drop);
            let _ = executor.events().send(Event::BootResumed);
            back?;
        }
        other => other?,
    }
    Ok(session.device())
}

/// Whether the device in DFU mode is a running iBSS: it names neither its
/// version (`SRTG`), as the boot ROM does, nor a tool's mark.
fn ibss_runs(identity: &orchard_usb::Identity) -> bool {
    identity.chip.is_some() && identity.iboot.is_none() && identity.pwned.is_none()
}

/// Sends the iBSS to the entered boot ROM. True when the upload's end was not
/// confirmed but the iBSS runs.
fn send_ibss(session: &mut Session<Host>, ibss: &[u8], two_stage: bool, say: &mut dyn FnMut(&str)) -> Result<bool> {
    fresh_dfu_after_gaster(session, say)?;

    say("Sending the patched iBSS");
    let mut dfu = session.dfu()?;
    let sent = dfu.send(ibss, session.timeout(Duration::from_secs(60))?).map_err(usb::error);
    drop(dfu);
    // The boot ROM can have taken the iBSS while the answer to the upload's
    // end got lost (a Mac's "not responding", 0xe00002ed): then the iBSS
    // runs, and only what shows up on USB says so. The error stands when it
    // does not show up.
    match sent {
        Ok(()) => Ok(false),
        Err(e) => {
            say(&format!("The upload's end was not confirmed ({}); looking whether the iBSS runs", e.message));
            if !runs_after_unconfirmed(session, two_stage) {
                return Err(e);
            }
            say("The iBSS runs: going on");
            Ok(true)
        }
    }
}

/// The chips before A9, whose storage is writable only when the kernel is
/// started with `-restore`.
const RESTORE_MODE: [&str; 3] = ["s5l8960x", "t7000", "t7001"];

/// iBoot builds the kernel's boot arguments for a ramdisk from fixed
/// strings (`rd=md0`, ` -progress`, ` -restore`). For the experimental
/// ramdisk boot ` -progress` becomes ` serial=3`, so that the kernel writes
/// its log to the serial console (the usbliter8 board passes it through),
/// and ` -restore` becomes ` wdt=-1`: with `-restore` the NVMe driver
/// starts in its restore mode and publishes the storage with 0 bytes
/// ("disk0: media is not formatted", J71b, 2026-12-03), and the watchdog
/// stays off as in Legacy iOS Kit's ramdisk boot, which leaves out
/// `-restore` from A9 on. Before A9 (`restore_mode`) ` -restore` stays:
/// without it the storage driver there publishes the storage read-only
/// (IOMedia `Writable` false, every open for writing "Permission denied",
/// APFS's resize status 49165: j81 on iOS 15.8.4, 2026-12-20).
fn ramdisk_boot_args(iboot: &[u8], restore_mode: bool) -> Vec<u8> {
    let mut out = iboot.to_vec();
    for (from, to) in [(&b" -progress\0"[..], &b" serial=3\0\0"[..]), (b" -restore\0", b" wdt=-1\0\0\0")] {
        if restore_mode && from.starts_with(b" -restore") {
            continue;
        }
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

/// After an iBSS upload whose end was not confirmed: whether the iBSS shows
/// up anyway within half a minute, as it does when it runs: in DFU mode as
/// an iBSS where an iBEC follows (`two_stage`; [`ibss_runs`]: a boot ROM
/// that came back, with a tool's mark or without one, is none), else in
/// recovery mode (the patched iBoot).
fn runs_after_unconfirmed(session: &mut Session<Host>, two_stage: bool) -> bool {
    let until = Instant::now() + Duration::from_secs(30);
    let wanted = if two_stage { Mode::Dfu } else { Mode::Recovery };
    while Instant::now() < until {
        if session.wait_for(wanted, Duration::from_secs(1)).is_ok_and(|d| !two_stage || ibss_runs(&d.identity)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// gaster leaves the boot ROM mid-transfer; the iBSS needs a fresh DFU
/// session. CLRSTATUS ends the old one: on macOS it is answered and a USB
/// reset starts the new session; on Linux the boot ROM leaves USB before the
/// answer, which shows as a disconnect, and comes back by itself in a new,
/// idle session (gaster's mark stays). Sending CLRSTATUS to that new session
/// would start it over again, so it is sent once. On a Mac the answer can
/// also get lost while the boot ROM did take the request (an iPad mini 2 on
/// an Intel Mac: IOKit's "not responding"); then the device is opened again
/// and the hand-over goes on only if it reads idle. The boot ROM can also take
/// several connections before the host addresses it, so opening it is
/// retried for up to thirty seconds (ORCHARD_GASTER_RECONNECT_SECONDS).
fn fresh_dfu_after_gaster(session: &mut Session<Host>, say: &mut dyn FnMut(&str)) -> Result<()> {
    let start = Instant::now();
    let deadline = start + crate::flags::gaster_reconnect();
    let mut waited = false;
    loop {
        let error = match session.dfu() {
            Ok(mut dfu) => {
                let cleared = dfu.clear_status(session.timeout(Duration::from_secs(10))?);
                match after_clear(&cleared) {
                    AfterClear::Reset => {
                        // The clear was taken: that is what ends the old
                        // session. A reset the device no longer takes (it has
                        // left for its new session already: errno 22 on Linux)
                        // changes nothing; wait_marked below tells whether the
                        // boot ROM is back.
                        if let Err(e) = dfu.reset() {
                            say(&format!("The USB reset after the DFU clear was not taken ({e}); going on"));
                        }
                        break;
                    }
                    // Leaving mid-transfer can also end it with a protocol error
                    // (Linux EPROTO: Kind::Fault), as on an A7 (N51); wait_marked
                    // below still requires the boot ROM back with gaster's mark.
                    AfterClear::NewSession => {
                        say("The boot ROM started a new DFU session");
                        break;
                    }
                    AfterClear::CheckIdle => {
                        let Err(e) = cleared else { unreachable!("only a failed clear is checked") };
                        // Once: open the marked device again and read its status.
                        drop(dfu);
                        wait_marked(session, deadline, "after its DFU clear went unanswered")?;
                        // The boot ROM can need a moment after the lost answer
                        // before it takes a request again: an iPad Pro
                        // 12.9-inch on an Apple silicon Mac did not read idle
                        // at once and did a moment later, every time.
                        let timeout = session.timeout(Duration::from_secs(10))?;
                        let idle = idle_within(IDLE_PATIENCE, Duration::from_millis(250), || {
                            session.dfu().is_ok_and(|mut dfu| reads_idle(&mut *dfu, timeout))
                        });
                        if !idle {
                            return Err(usb::error(e));
                        }
                        say("The boot ROM is idle after its DFU clear went unanswered");
                        break;
                    }
                }
            }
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

/// What the hand-over after gaster does once CLRSTATUS has returned.
#[derive(Debug, PartialEq)]
enum AfterClear {
    /// Answered: a USB reset starts the new session.
    Reset,
    /// The boot ROM left USB and comes back in a new session by itself.
    NewSession,
    /// Any other error: the answer may be lost although the request was
    /// taken, so the device is opened again and must read idle.
    CheckIdle,
}

fn after_clear(cleared: &std::result::Result<(), orchard_usb::Error>) -> AfterClear {
    match cleared {
        Ok(()) => AfterClear::Reset,
        Err(e) if matches!(e.kind, orchard_usb::Kind::Disconnected | orchard_usb::Kind::Fault) => {
            AfterClear::NewSession
        }
        Err(_) => AfterClear::CheckIdle,
    }
}

/// How long the boot ROM gets to read idle after an unanswered CLRSTATUS.
const IDLE_PATIENCE: Duration = Duration::from_secs(3);

/// Asks `idle` until it says yes or `patience` is over, `pause` apart. The
/// first question is asked at once, and one is always asked.
fn idle_within(patience: Duration, pause: Duration, mut idle: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + patience;
    loop {
        if idle() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(pause);
    }
}

/// One status read: OK and dfuIDLE (state 2). Anything else, an error
/// included, is not idle.
fn reads_idle(dfu: &mut dyn DfuMode, timeout: Duration) -> bool {
    matches!(dfu.status(timeout), Ok(status) if status.status == 0 && status.state == 2)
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
    chip: &Chip,
    store: &Store,
    keys: Option<&Path>,
    release: Option<Vec<u8>>,
    image: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    say("Preparing m1n1");
    // The release's build for the board, else Orchard's published one; the
    // caller's own (--m1n1) goes before both, inside `image`.
    let (input, problem) = match release {
        Some(release) => (release, None),
        None => match published_arm_m1n1(store, board, chip) {
            Ok(published) => (published, None),
            Err(e) => (Vec::new(), Some(e)),
        },
    };
    let m1n1 = image(&input)?;
    if !orchard_formats::m1n1::is_macho_arm(&m1n1) {
        return Err(problem.unwrap_or_else(|| {
            Error::new(Code::NotFound, "Orchard's current build publishes no 32-bit m1n1 for this board").hint("give one with --m1n1 FILE (m1n1-armv7.macho), or update: orchard data update")
        }));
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

/// Where a 32-bit board's restore system comes from.
enum Restore32From<'a> {
    /// The board's firmware, with this program in the ramdisk.
    Firmware(&'a orchard_boards::ramdisk::Program<'a>),
    /// `ramdisk.img3`, `devicetree.img3` and `kernelcache.img3` of a
    /// folder, each unencrypted, the ramdisk with its program.
    Folder(std::path::PathBuf),
}

/// What Apple's restore kernel is told on a 32-bit board: its root is the
/// ramdisk, and a program that Apple didn't sign runs. The string every
/// run on the iPhone 4s had (iOS 8.4.1's restore kernel). Never `nand-enable-reformat`, which Apple's own restore
/// arguments carry and which lets the flash driver erase and reformat the
/// storage.
const RESTORE_BOOTARGS: &str = "rd=md0 -v wdt=-1 amfi=0xff amfi_get_out_of_my_way=1 cs_enforcement_disable=1 pio-error=0 debug=0x14";

/// [`start_arm`] with Apple's restore ramdisk, device tree and restore
/// kernel in place of m1n1, in the order a restore sends them. The kernel's
/// boot arguments are [`RESTORE_BOOTARGS`], or for a test
/// `ORCHARD_IBOOT32_BOOTARGS`, which has to name the ramdisk.
fn start_arm_ramdisk(session: &mut Session<Host>, catalog: &Catalog, board: &Board, store: &Store, keys: Option<&Path>, from: Restore32From, say: &mut dyn FnMut(&str)) -> Result<()> {
    let bootargs = std::env::var("ORCHARD_IBOOT32_BOOTARGS").unwrap_or_else(|_| RESTORE_BOOTARGS.into());
    if !bootargs.split(' ').any(|a| a == "rd=md0") || bootargs.contains("nand-enable-reformat") {
        return Err(Error::new(Code::InvalidInput, "ORCHARD_IBOOT32_BOOTARGS must name rd=md0 and must not have nand-enable-reformat"));
    }
    let plan = boot_firmware::Plan::new(catalog, board, Some("iboot"))?.with_boot_args(&bootargs);
    let restore = match from {
        Restore32From::Firmware(program) => {
            say("Preparing Apple's restore system");
            plan.img3_restore(board, store, keys, program.binary, program.token)?
        }
        Restore32From::Folder(folder) => {
            let read = |name: &str, kind: &[u8; 4]| -> Result<Vec<u8>> {
                let path = folder.join(name);
                let bytes = std::fs::read(&path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
                let image = orchard_formats::img3::Image::parse(&bytes).map_err(|e| Error::new(Code::Format, format!("{}: {e}", path.display())))?;
                let tag: Vec<u8> = kind.iter().rev().copied().collect();
                if image.encrypted || bytes[16..20] != tag[..] {
                    return Err(Error::new(Code::Format, format!("{}: not an unencrypted IMG3 of type {}", path.display(), String::from_utf8_lossy(kind))));
                }
                Ok(bytes)
            };
            boot_firmware::Restore32 { ramdisk: read("ramdisk.img3", b"rdsk")?, devicetree: read("devicetree.img3", b"dtre")?, kernel: read("kernelcache.img3", b"krnl")? }
        }
    };
    let (ramdisk, devicetree, kernel) = (restore.ramdisk, restore.devicetree, restore.kernel);

    say("Preparing the patched iBoot");
    let firmware = plan.prepare(board, store, &Boot { chain: Some("iboot"), keys, im4m: None })?;
    if firmware.needs_device() {
        return Err(Error::new(Code::NotFound, "the firmware's keys are not in the board data"));
    }
    let images = firmware.finish(store)?;

    let mut recovery = into_ibec(session, &images, say)?;
    say("Sending Apple's restore ramdisk");
    recovery.send(&ramdisk, session.timeout(Duration::from_secs(300))?).map_err(usb::error)?;
    acknowledged(recovery.command("ramdisk", session.timeout(Duration::from_secs(30))?).map_err(usb::error)?, "ramdisk")?;
    say("Sending Apple's device tree");
    recovery.send(&devicetree, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    acknowledged(recovery.command("devicetree", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?, "devicetree")?;
    say("Sending Apple's restore kernel");
    recovery.send(&kernel, session.timeout(Duration::from_secs(120))?).map_err(usb::error)?;
    say("Starting Apple's restore kernel");
    recovery.command("bootx", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    Ok(())
}

/// The patched iBEC for an iBSS that an entered boot ROM started: encrypted
/// where the firmware's own is. Firmware that is not encrypted (the iPad 4's
/// iOS 10.3.4) has no encrypted one; there the plain image is the form the
/// firmware's own has.
fn checkm8_ibec(images: &boot_firmware::Images) -> Result<&[u8]> {
    pack::file(images, "ibec.encrypted.img3").or_else(|_| pack::file(images, "ibec.plain.img3"))
}

/// How the start of the iBSS on a boot ROM entered by checkm8 ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    /// The request went through: the iBSS is waited for as usual.
    Confirmed,
    /// The request's end was lost, and the iBSS was then seen running.
    Runs,
}

/// What follows the request that starts the iBSS: where it failed, `runs`
/// says whether the iBSS shows up all the same; if not, the request's own
/// error is the answer.
fn after_start(started: Result<()>, runs: impl FnOnce() -> bool) -> Result<Started> {
    match started {
        Ok(()) => Ok(Started::Confirmed),
        Err(_) if runs() => Ok(Started::Runs),
        Err(e) => Err(e),
    }
}

/// The patched iBEC for the iBSS as it was started. After a confirmed
/// start, as this route has always sent it ([`checkm8_ibec`]). After a
/// start whose reply was lost, the plain image: it has nothing to decrypt,
/// so a running iBSS takes it whatever the state of the device's key (the
/// kDFU branch sends it for that reason), and it is the image the iPhone
/// 4s took in exactly this state, an iBSS started on a boot ROM that
/// checkm8 entered (2026-12-30, both runs).
fn ibec_after(images: &boot_firmware::Images, started: Started) -> Result<&[u8]> {
    match started {
        Started::Confirmed => checkm8_ibec(images),
        Started::Runs => pack::file(images, "ibec.plain.img3"),
    }
}

/// What a 32-bit m1n1 is sent for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmUse {
    /// Starting the installed system from its boot entries (`orchard launch`):
    /// only a build that starts `architecture arm` entries will do.
    Launch,
    /// Carrying the install system behind it.
    Install,
}

/// Which m1n1 this run chose last, and from where: said when a start fails.
static CHOSEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Where the m1n1 this run chose for a 32-bit board came from ("the
/// release's build", "the build kept from …"), once one was chosen.
pub fn chosen_m1n1() -> Option<String> {
    CHOSEN.lock().expect("chosen m1n1").clone()
}

/// The 32-bit m1n1 for `board` and where it came from; None on a chip that
/// is not a 32-bit one. In order: the caller's (--m1n1); the release's, when
/// the run reads one (kept for the device, `ecid`, as the one that starts its
/// system); for a launch, the one kept for the device, else the newest
/// downloaded release build for the board; Orchard's published build. A
/// launch takes only a build that starts the system's 32-bit entries
/// ([`crate::installed::starts_arm_entries`]); an m1n1 named explicitly
/// (--m1n1, --index) that can't is refused rather than passed over.
pub fn arm_m1n1(executor: &Executor, board: &str, ecid: Option<&str>, purpose: ArmUse) -> Result<Option<(Vec<u8>, String)>> {
    use crate::installed;
    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(board)?;
    let chip = catalog.board_chip(&board)?;
    if chip.image_format != "img3" {
        return Ok(None);
    }
    let starts = |m1n1: &[u8]| purpose == ArmUse::Install || installed::starts_arm_entries(m1n1);
    let predates = "its boot manager predates 32-bit entries (it lists them as \"architecture is not aa64\")";
    let chosen = |m1n1: Vec<u8>, from: String| {
        orchard_cache::note!("{} ibss: m1n1 for {}: {from}", crate::install::stamp(), board.name);
        *CHOSEN.lock().expect("chosen m1n1") = Some(from.clone());
        Ok(Some((m1n1, from)))
    };
    if let Some(given) = executor.given_m1n1()? {
        if !starts(&given) {
            return Err(Error::new(Code::InvalidInput, format!("the m1n1 given with --m1n1 can't start the installed system: {predates}"))
                .hint("give a build with 32-bit boot entries (OrchardLinux/m1n1 \"bls: accept the 32-bit build's own architecture\"), or leave --m1n1 out"));
        }
        return chosen(given, "the one given with --m1n1".into());
    }
    if executor.has_index() {
        if let Some(release) = crate::chain::release_m1n1_armv7(executor, &board.name)? {
            if !starts(&release) {
                return Err(Error::new(Code::InvalidInput, format!("the release's m1n1 can't start the installed system: {predates}")).hint("launch with a newer release (--index), or leave --index out"));
            }
            if let Some(ecid) = ecid {
                if let Err(e) = installed::remember(executor.cache(), ecid, &board.name, &release, &executor.index()) {
                    orchard_cache::note!("{} ibss: the release's m1n1 was not kept for this device: {e}", crate::install::stamp());
                }
            }
            return chosen(release, "the release's build".into());
        }
    }
    if purpose == ArmUse::Launch {
        if let Some((kept, index)) = ecid.and_then(|ecid| installed::remembered(executor.cache(), ecid, &board.name)) {
            return chosen(kept, format!("the build kept for this device from {}", if index.is_empty() { "its release" } else { &index }));
        }
        if let Some((downloaded, path)) = installed::downloaded(executor.cache(), &board.name) {
            return chosen(downloaded, format!("the newest downloaded release build ({})", path.display()));
        }
    }
    let store = Store::open(Some(executor.cache()))?;
    let why = match published_arm_m1n1(&store, &board, &chip) {
        Ok(published) if starts(&published) => return chosen(published, "Orchard's published build".into()),
        Ok(_) => format!("Orchard's published m1n1 for the {} can't start it yet: {predates}", board.display_name),
        Err(e) if purpose == ArmUse::Install => return Err(e),
        Err(e) => e.to_string(),
    };
    Err(Error::new(Code::NotFound, format!("no m1n1 here starts the system installed on the {}. {why}", board.display_name))
        .hint("launch once with the release the system came from: orchard launch --index SOURCE (its index.toml or URL); later launches keep its m1n1"))
}

/// Whether a run on the 32-bit `board` has an m1n1 that starts on it (and,
/// for a launch, starts the installed system): checked, and kept in the
/// cache, before the device leaves iOS for kDFU, so a run that can't go on
/// stops with the phone still in iOS.
pub fn arm_m1n1_ready(executor: &Executor, board: &str, ecid: Option<&str>, purpose: ArmUse) -> Result<()> {
    arm_m1n1(executor, board, ecid, purpose).map(drop)
}

/// Orchard's published 32-bit m1n1 for `board`: the board's own build,
/// the one kept here at once (the newest is fetched in the background for
/// the next start), else from the newest build's record; the
/// generic build where none is published for the board, and on a chip that
/// needs the board's own build (`board`, the A6), only a generic build that
/// arms the chip's watchdog itself.
fn published_arm_m1n1(store: &Store, board: &Board, chip: &Chip) -> Result<Vec<u8>> {
    let names = arm_m1n1_files(&board.name);
    if let Some(held) = loaders::existing(store) {
        let offers_own = held.loaders.get("m1n1").is_some_and(|l| l.files.iter().any(|f| f.asset == names[0]));
        let here = match offers_own || chip.m1n1 == "board" {
            true => loaders::cached(store, &held, "m1n1", &names[0]),
            false => loaders::cached(store, &held, "m1n1", &names[1]),
        };
        if let Some(m1n1) = here {
            loaders::refresh(store);
            return Ok(m1n1);
        }
    }
    let own = |record: &loaders::Record| loaders::file(store, record, "m1n1", &names[0]).ok();
    // Not here yet: the newest build's record.
    let record = loaders::resolve(store).ok();
    if let Some(m1n1) = record.as_ref().and_then(own) {
        return Ok(m1n1);
    }
    if chip.m1n1 == "board" {
        let generic = record.as_ref().and_then(|record| loaders::file(store, record, "m1n1", &names[1]).ok());
        return generic_on_board_chip(generic, &board.display_name, &chip.name, &names[0]);
    }
    let record = record.ok_or_else(|| Error::new(Code::NotFound, "Orchard's published builds can't be read"))?;
    loaders::file(store, &record, "m1n1", &names[1])
}

/// On a chip that needs the board's own build, where Orchard publishes none:
/// the generic build if it arms the chip's watchdog itself, else the
/// refusal that asks for the board's build.
fn generic_on_board_chip(generic: Option<Vec<u8>>, board: &str, chip: &str, own: &str) -> Result<Vec<u8>> {
    match generic {
        Some(m1n1) if arms_chip_watchdog(&m1n1) => Ok(m1n1),
        _ => Err(Error::new(Code::NotFound, format!("Orchard publishes no m1n1 for the {board} yet, and the generic 32-bit build doesn't start on the {chip}"))
            .hint(format!("give the board's build with --m1n1 FILE ({own}), or launch with the release the system came from: --index SOURCE"))),
    }
}

/// Whether a generic 32-bit m1n1 arms the watchdog by the chip-id it reads
/// from the ADT (OrchardLinux/m1n1 "arm32: wdt: Arm the S5L8950X watchdog
/// from its chip-id"). The A6's iBEC leaves the watchdog off for bootx, and
/// at an address the ADT gives only later, so only a build that arms it
/// itself starts there and hands it on to Linux. That code prints this line
/// when it arms it and is compiled in exactly when the line is: a build
/// before it, or one whose watchdog is fixed when it is built
/// (`A32_EARLY_WDT_SECS`), doesn't carry it. Published builds name no m1n1
/// commit, so the build's own line is the signal; a reworded line makes
/// this refuse, never start a build without the watchdog.
fn arms_chip_watchdog(m1n1: &[u8]) -> bool {
    const LINE: &[u8] = b"WDT armed for chip 0x";
    m1n1.windows(LINE.len()).any(|w| w == LINE)
}

fn arm_m1n1_files(board: &str) -> [String; 2] {
    [format!("m1n1-armv7-{board}.macho"), "m1n1-armv7.macho".to_owned()]
}

/// On a 32-bit board: starts the patched iBSS and sends the patched iBEC of
/// `images`, then returns the iBEC in recovery mode. From a boot ROM that
/// checkm8 from a Pico entered, the iBSS is started and the iBEC goes as the
/// firmware's own is, encrypted or not; in kDFU the iBSS runs already and
/// the device's key is off, so the iBEC goes unencrypted. The pauses are
/// Project Cascadia's (`devices/a5/tools/flash.sh`).
pub(crate) fn into_ibec(session: &mut Session<Host>, images: &boot_firmware::Images, say: &mut dyn FnMut(&str)) -> Result<Box<dyn orchard_device::host::RecoveryMode>> {
    if session.check()?.mode != Mode::Dfu {
        return Err(fail("the device is no longer in DFU mode"));
    }
    let kdfu = session.device().identity.pwned.is_none();
    match session.device().identity.pwned.clone().as_deref() {
        Some("checkm8") => {
            // Found before the iBSS starts: nothing is sent without it.
            let (confirmed, seen_running) = (ibec_after(images, Started::Confirmed)?, ibec_after(images, Started::Runs)?);
            say("Starting the patched iBSS on the entered boot ROM");
            let mut dfu = session.dfu()?;
            let started = dfu.start_pwned(Pwned::Checkm8, pack::file(images, "ibss.raw")?, session.timeout(Duration::from_secs(60))?).map_err(usb::error);
            drop(dfu);
            // As on the usbliter8 route: the iBSS can start while the
            // request that starts it goes unanswered (a Mac's 0xe00002ed,
            // on an iPhone 4s 2026-12-30). Only what shows up on USB says
            // so; the error stands when no iBSS does.
            if let Err(e) = &started {
                say(&format!("The start was not confirmed ({}); looking whether the iBSS runs", e.message));
            }
            let ibec = match after_start(started.map(drop), || runs_after_unconfirmed(session, true))? {
                Started::Confirmed => {
                    std::thread::sleep(Duration::from_secs(2));
                    say("Waiting for the iBSS");
                    if let Some(mark) = &session.wait_again(Duration::from_secs(30))?.identity.pwned {
                        return Err(fail(format!("the boot ROM is back (marked {mark}); the iBSS did not start")));
                    }
                    confirmed
                }
                // Seen running already: no second wait for it.
                Started::Runs => {
                    say("The iBSS runs: going on");
                    seen_running
                }
            };
            say("Sending the patched iBEC");
            let mut dfu = session.dfu()?;
            dfu.send(ibec, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_ibss_is_told_from_the_boot_rom() {
        let id = |serial| orchard_usb::Identity::parse(serial);
        assert!(ibss_runs(&id("CPID:8960 CPRV:11 CPFM:03 SCEP:01 BDID:10 ECID:0011223344556677 IBFL:1D")));
        assert!(!ibss_runs(&id("CPID:8960 BDID:10 ECID:0011223344556677 SRTG:[iBoot-1704.10]")));
        assert!(!ibss_runs(&id("CPID:8960 BDID:10 ECID:0011223344556677 SRTG:[iBoot-1704.10] PWND:[gaster]")));
    }

    #[test]
    fn a_wrapped_ibecs_restore_boot_arguments_are_replaced_in_place() {
        let im4m = orchard_formats::der::write(orchard_formats::der::SEQUENCE, &orchard_formats::der::write(orchard_formats::der::IA5_STRING, b"IM4M"));
        let ibec = b"code rd=md0\0 -progress\0 -restore\0 more".to_vec();
        let wrapped = orchard_formats::img4::wrap(b"ibec", &ibec, &im4m).unwrap();
        let with = ramdisk_boot_args(&wrapped, false);
        assert_eq!(with.len(), wrapped.len());
        assert_eq!(with, orchard_formats::img4::wrap(b"ibec", b"code rd=md0\0 serial=3\0\0 wdt=-1\0\0\0 more", &im4m).unwrap());
        // Before A9 the kernel keeps its restore mode: the storage is read-only without it.
        let with = ramdisk_boot_args(&wrapped, true);
        assert_eq!(with, orchard_formats::img4::wrap(b"ibec", b"code rd=md0\0 serial=3\0\0 -restore\0 more", &im4m).unwrap());
    }

    /// The reply to the iBSS's start can get lost on a Mac while the iBSS
    /// runs (an iPhone 4s, 2026-12-30: 0xe00002ed, and the run gave up on a
    /// start that had worked).
    #[test]
    fn a_start_whose_reply_was_lost_goes_on_only_where_the_ibss_runs() {
        let lost = || Err(usb::error(usb_error(orchard_usb::Kind::Other)));
        let both = images(&["ibss.raw", "ibec.plain.img3", "ibec.encrypted.img3"]);
        // Normal: confirmed, nothing is looked for, and the iBEC as ever.
        let started = after_start(Ok(()), || panic!("a confirmed start is not looked at")).unwrap();
        assert_eq!(started, Started::Confirmed);
        assert_eq!(ibec_after(&both, started).unwrap(), b"ibec.encrypted.img3");
        // The reply lost and the iBSS runs: on, with the plain iBEC.
        let started = after_start(lost(), || true).unwrap();
        assert_eq!(started, Started::Runs);
        assert_eq!(ibec_after(&both, started).unwrap(), b"ibec.plain.img3");
        // The reply lost and no iBSS shows up (the boot ROM is back): the
        // request's own error.
        let error = after_start(lost(), || false).unwrap_err();
        assert_eq!(error.to_string(), usb::error(usb_error(orchard_usb::Kind::Other)).to_string());
    }

    /// What counts as the iBSS running after such a start: never a boot
    /// ROM that came back, with the tool's mark or without it.
    #[test]
    fn a_boot_rom_that_came_back_is_no_running_ibss() {
        let id = |serial| orchard_usb::Identity::parse(serial);
        assert!(ibss_runs(&id("CPID:8940 CPRV:21 CPFM:03 SCEP:01 BDID:0A ECID:0011223344556677 IBFL:1B")));
        assert!(!ibss_runs(&id("CPID:8940 BDID:0A ECID:0011223344556677 SRTG:[iBoot-1145.3] PWND:[checkm8]")));
        assert!(!ibss_runs(&id("CPID:8940 BDID:0A ECID:0011223344556677 SRTG:[iBoot-1145.3]")));
    }

    fn images(names: &[&str]) -> boot_firmware::Images {
        names.iter().map(|name| ((*name).to_owned(), name.as_bytes().to_vec())).collect()
    }

    #[test]
    fn an_entered_boot_rom_takes_the_ibec_as_the_firmware_has_it() {
        let encrypted = images(&["ibss.raw", "ibec.plain.img3", "ibec.encrypted.img3"]);
        assert_eq!(checkm8_ibec(&encrypted).unwrap(), b"ibec.encrypted.img3");
        let unencrypted = images(&["ibss.raw", "ibec.plain.img3"]);
        assert_eq!(checkm8_ibec(&unencrypted).unwrap(), b"ibec.plain.img3");
        assert!(checkm8_ibec(&images(&["ibss.raw"])).is_err());
    }

    fn usb_error(kind: orchard_usb::Kind) -> orchard_usb::Error {
        orchard_usb::Error { action: "DFU clear status", kind, detail: "test".into() }
    }

    #[test]
    fn only_an_unexplained_clear_error_is_checked_for_idle() {
        use orchard_usb::Kind;
        assert_eq!(after_clear(&Ok(())), AfterClear::Reset);
        assert_eq!(after_clear(&Err(usb_error(Kind::Disconnected))), AfterClear::NewSession);
        assert_eq!(after_clear(&Err(usb_error(Kind::Fault))), AfterClear::NewSession);
        // IOKit's 0xe00002ed (not responding) on an Intel Mac arrives as Other.
        assert_eq!(after_clear(&Err(usb_error(Kind::Other))), AfterClear::CheckIdle);
    }

    struct Reads(std::result::Result<orchard_usb::dfu::Status, orchard_usb::Error>);

    impl DfuMode for Reads {
        fn status(&mut self, _: Duration) -> std::result::Result<orchard_usb::dfu::Status, orchard_usb::Error> {
            self.0.clone()
        }
        fn clear_status(&mut self, _: Duration) -> std::result::Result<(), orchard_usb::Error> {
            unreachable!("the check only reads the status")
        }
        fn abort(&mut self, _: Duration) -> std::result::Result<(), orchard_usb::Error> {
            unreachable!("the check only reads the status")
        }
        fn reset(&mut self) -> std::result::Result<(), orchard_usb::Error> {
            unreachable!("the check only reads the status")
        }
        fn send(&mut self, _: &[u8], _: Duration) -> std::result::Result<(), orchard_usb::Error> {
            unreachable!("the check only reads the status")
        }
        fn start_pwned(&mut self, _: Pwned, _: &[u8], _: Duration) -> std::result::Result<Sent, orchard_usb::Error> {
            unreachable!("the check only reads the status")
        }
    }

    fn status(status: u8, state: u8) -> Reads {
        Reads(Ok(orchard_usb::dfu::Status { status, state, state_name: "test", poll_timeout_ms: 0 }))
    }

    #[test]
    fn only_ok_and_dfu_idle_reads_idle() {
        let t = Duration::from_secs(1);
        assert!(reads_idle(&mut status(0, 2), t));
        assert!(!reads_idle(&mut status(0, 5), t), "dfuDNLOAD-IDLE");
        assert!(!reads_idle(&mut status(0, 10), t), "dfuERROR");
        assert!(!reads_idle(&mut status(14, 2), t), "an error status");
        assert!(!reads_idle(&mut Reads(Err(usb_error(orchard_usb::Kind::Other))), t));
    }

    #[test]
    fn idle_is_asked_again_until_the_patience_is_over() {
        let pause = Duration::from_millis(1);
        // Idle at once: one question.
        let mut asked = 0;
        assert!(idle_within(Duration::from_secs(5), pause, || {
            asked += 1;
            true
        }));
        assert_eq!(asked, 1);
        // Not idle at once, idle on the third question.
        let mut asked = 0;
        assert!(idle_within(Duration::from_secs(5), pause, || {
            asked += 1;
            asked == 3
        }));
        assert_eq!(asked, 3);
        // Never idle: it ends, and with no patience it still asks once.
        assert!(!idle_within(Duration::from_millis(20), pause, || false));
        let mut asked = 0;
        assert!(!idle_within(Duration::ZERO, pause, || {
            asked += 1;
            false
        }));
        assert_eq!(asked, 1);
    }

    #[test]
    fn a_board_specific_armv7_loader_precedes_the_generic_fallback() {
        assert_eq!(arm_m1n1_files("n42"), ["m1n1-armv7-n42.macho", "m1n1-armv7.macho"]);
    }

    /// A generic build with the chip-id watchdog: the line its
    /// `wdt_early_init()` prints, amid the rest of the Mach-O.
    fn with_chip_watchdog() -> Vec<u8> {
        let mut m1n1 = b"\xce\xfa\xed\xfe....architecture is not arm\0".to_vec();
        m1n1.extend_from_slice(b"WDT armed for chip 0x%x: %u s (found CTRL 0x%x, counter %s)\n\0");
        m1n1.extend_from_slice(b"WDT left armed (%u s window, now 0x%x ticks)\n\0");
        m1n1
    }

    #[test]
    fn the_a6_takes_the_generic_build_that_arms_its_watchdog() {
        let generic = with_chip_watchdog();
        let taken = generic_on_board_chip(Some(generic.clone()), "iPhone 5 (Global)", "A6", "m1n1-armv7-n42.macho").unwrap();
        assert_eq!(taken, generic);
    }

    #[test]
    fn the_a6_refuses_a_generic_build_without_the_chip_watchdog() {
        let refused = |generic: Option<Vec<u8>>| generic_on_board_chip(generic, "iPhone 5 (Global)", "A6", "m1n1-armv7-n42.macho").unwrap_err();
        // Before the chip-id watchdog: the early watchdog only at build time.
        let older = b"\xce\xfa\xed\xfe....WDT left armed (%d s from entry, now 0x%x ticks)\n\0".to_vec();
        // The same code with the watchdog fixed at build time: its hand-over
        // line, not the one that arms it by chip-id.
        let fixed = b"\xce\xfa\xed\xfe....WDT left armed (%u s window, now 0x%x ticks)\n\0".to_vec();
        for e in [refused(Some(older)), refused(Some(fixed)), refused(None)] {
            assert_eq!(e.code, Code::NotFound);
            assert_eq!(e.message, "Orchard publishes no m1n1 for the iPhone 5 (Global) yet, and the generic 32-bit build doesn't start on the A6");
            assert_eq!(
                e.hint.as_deref(),
                Some("give the board's build with --m1n1 FILE (m1n1-armv7-n42.macho), or launch with the release the system came from: --index SOURCE")
            );
        }
    }

    #[test]
    fn only_the_chip_id_line_marks_the_watchdog() {
        assert!(arms_chip_watchdog(&with_chip_watchdog()));
        assert!(!arms_chip_watchdog(b"WDT armed for chip"));
        assert!(!arms_chip_watchdog(b""));
    }
}
