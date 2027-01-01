//! `launch --disk [FILE]`: starts a system that was installed into a disk
//! file on this computer (`install --disk`), with the device in DFU mode,
//! and serves the file to it until the system shuts down (orchard's
//! `docs/live-root.md`, part 5). The entry comes from the file's own boot
//! partition; its initrd (orchard's stage 1) gets the disk hook appended,
//! which attaches the file over USB before the root is looked for.
use crate::args::Global;
use crate::commands::install::LaunchArgs;
use crate::output::{self, Output, Report};
use orchard_boards::catalog::Catalog;
use orchard_boards::{install_env, pack};
use orchard_cache::{Code, Error, Result};
use orchard_device::select::Selector;
use orchard_device::session::Session;
use orchard_runtime::disk_file::{self, Serving};
use orchard_runtime::driver::Options;
use orchard_usb::{Host, Mode};
use serde::Serialize;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub fn launch(global: &Global, args: &LaunchArgs, file: Option<&Path>) -> ExitCode {
    output::finish(global, run(global, args, file))
}

#[derive(Serialize)]
struct Ended {
    file: String,
    entry: String,
    board: String,
    /// How long the system ran from the disk file.
    seconds: f64,
}

impl Report for Ended {
    fn human(&self) -> Vec<u8> {
        format!("The system shut down after {:.0} s; {} is closed\n", self.seconds, self.file).into_bytes()
    }
}

#[derive(Serialize)]
struct Listed {
    id: String,
    title: String,
    kernel: String,
    default: bool,
}

#[derive(Serialize)]
struct Entries {
    file: String,
    /// Which device and system it was made for (orchard/disk.json).
    made_for: Option<serde_json::Value>,
    entries: Vec<Listed>,
}

impl Report for Entries {
    fn human(&self) -> Vec<u8> {
        let mut out = format!("{}\n", self.file);
        for e in &self.entries {
            out.push_str(&format!("{} {}  {}  {}\n", if e.default { "*" } else { " " }, e.id, e.title, e.kernel));
        }
        out.into_bytes()
    }
}

fn ecid_of(text: Option<&str>) -> Option<u64> {
    u64::from_str_radix(text?.trim_start_matches("0x"), 16).ok()
}

/// The disks folder's disk files made for this device, and those of its
/// board (for the message when there is not exactly one).
fn disks_for(ecid: u64, board: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut mine = Vec::new();
    let mut board_wide = Vec::new();
    let Ok(dir) = std::fs::read_dir(disk_file::folder()) else { return (mine, board_wide) };
    let mut paths: Vec<PathBuf> = dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "img")).collect();
    paths.sort();
    for path in paths {
        let Ok(boot) = disk_file::boot(&path) else { continue };
        let record_board = boot.record.as_ref().and_then(|r| r.get("board")).and_then(|b| b.as_str()).map(str::to_owned);
        if boot.ecid() == Some(ecid) {
            mine.push(path.clone());
        }
        if record_board.as_deref() == Some(board) {
            board_wide.push(path);
        }
    }
    (mine, board_wide)
}

fn listed(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| format!("  {}", p.display())).collect::<Vec<_>>().join("\n")
}

/// Ctrl-C presses while the disk is served.
static INTERRUPTS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_interrupt(_: libc::c_int) {
    if INTERRUPTS.fetch_add(1, Ordering::SeqCst) >= 1 {
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(130) }
    }
}

fn run(global: &Global, args: &LaunchArgs, file: Option<&Path>) -> Result<Output> {
    let say = |message: &str| output::progress(global, message);
    let event = |value: serde_json::Value| {
        if global.json {
            println!("{value}");
        }
    };

    // --list: the file's entries, without a device.
    if args.list {
        let path = file.ok_or_else(|| Error::new(Code::InvalidInput, "--list with --disk needs the FILE"))?;
        let boot = disk_file::boot(path)?;
        let default = boot.chosen(None).map(|e| e.id.clone());
        let entries = boot
            .entries
            .iter()
            .map(|e| Listed { id: e.id.clone(), title: e.title.clone(), kernel: e.linux.clone(), default: Some(&e.id) == default.as_ref() })
            .collect();
        return Ok(Entries { file: path.display().to_string(), made_for: boot.record.clone(), entries }.into());
    }

    // The device, in DFU mode, as `orchard run` takes it: one running iOS
    // is guided there first, and a jailbroken 32-bit one goes into kDFU from
    // its own iOS, as install and launch take it.
    // A device waiting in m1n1's proxy already starts through it, with no
    // DFU round (not with --m1n1, which is to start).
    args.kdfu.apply().map_err(|e| Error::new(Code::InvalidInput, e))?;
    let data = global.data_dir()?;
    let catalog = Catalog::open(&data)?;
    // MediaTek's download mode, or a phone in lk2nd's fastboot: the device
    // is known by its port. A phone is there already when it is, so the boot
    // ROM's wait is only for no phone.
    let wait = match args.wait {
        0 => Duration::from_secs(u64::MAX / 4),
        s => Duration::from_secs(s),
    };
    let rom = match args.m1n1 {
        Some(_) => None,
        // A Galaxy in Samsung's download mode gets lk2nd first (approved).
        None => match super::samsung::fastboot_or_put(
            global,
            &catalog,
            &orchard_cache::store::Store::open(global.cache.as_deref())?,
            global.device.board.as_deref(),
            args.yes,
            wait,
            &say,
        )? {
            Some(phone) => Some(phone),
            None => super::run::mediatek_rom_within(global, wait)?,
        },
    };
    let parked = match (&args.m1n1, &rom) {
        (None, None) => super::run::parked(global),
        _ => None,
    };
    let (mut session, found, device) = match &parked {
        _ if rom.is_some() => {
            let rom = rom.clone().expect("checked");
            let selector = Selector { ecid: None, location: Some(rom.location.clone()), mode: Some(rom.mode), ..Default::default() };
            let session = Session::start(Host, &selector, None)?;
            let waits = match rom.mode {
                Mode::Fastboot => "lk2nd's fastboot",
                _ => "MediaTek's download mode",
            };
            let seen = orchard_runtime::identify(&catalog, &rom).ok_or_else(|| Error::new(Code::Unsupported, format!("the device in {waits} is no board the data knows")))?;
            say(&format!("{} in {waits}", seen.device.name));
            (session, rom, seen.device)
        }
        Some(found) => {
            let (session, device) = super::run::parked_session(&catalog, found)?;
            say(&format!("{} waiting in m1n1: it starts from there", device.name));
            (session, found.clone(), device)
        }
        None => {
            let global = &super::run::guide_first(global, "orchard launch", args.wait, !args.kdfu.no_kloader, orchard_runtime::flags::pwned_dfu_wait(), &say)?;
            let wait = match args.wait {
                0 => Duration::from_secs(u64::MAX / 4),
                s => Duration::from_secs(s),
            };
            say("Waiting for the device in DFU mode");
            let found = super::run::find(global, wait)?;
            let selector = Selector { ecid: found.identity.ecid.clone(), location: Some(found.location.clone()), mode: Some(Mode::Dfu), ..Default::default() };
            let session = Session::start(Host, &selector, None)?;
            let seen = orchard_runtime::identify(&catalog, session.device())
                .filter(|seen| !seen.device.board.is_empty())
                .ok_or_else(|| Error::new(Code::Unsupported, "the device in DFU mode is no board the data knows"))?;
            say(&format!("{} in DFU mode", seen.device.name));
            (session, found, seen.device)
        }
    };
    let board = catalog.board(&device.board)?;
    let ecid = ecid_of(found.identity.ecid.as_deref().or(rom.as_ref().map(|_| device.id.0.as_str()))).ok_or_else(|| Error::new(Code::Format, "the device's ECID is not hex"))?;

    // The disk file: the one given, else the disks folder's one made for this device.
    let path = match file {
        Some(path) => path.to_owned(),
        None => {
            let (mine, board_wide) = disks_for(ecid, &device.board);
            match mine.as_slice() {
                [one] => one.clone(),
                [] if board_wide.is_empty() => {
                    return Err(Error::new(Code::NotFound, format!("no disk file for this {} in {}", device.name, disk_file::folder().display()))
                        .hint("install into one with orchard install NAME --disk"));
                }
                [] => {
                    return Err(Error::new(Code::NotFound, format!("no disk file was made with this device; these were made with another {}:\n{}", device.name, listed(&board_wide)))
                        .hint("start one of them with --disk FILE"));
                }
                several => {
                    return Err(Error::new(Code::Ambiguous, format!("several disk files were made with this device:\n{}", listed(several))).hint("name one: --disk FILE"));
                }
            }
        }
    };
    let boot = disk_file::boot(&path)?;
    // Made with another device of the same model: data read from that one
    // (calibration, addresses) may not fit this one.
    if let Some(made_for) = boot.ecid().filter(|e| *e != ecid) {
        let question = format!("{} was made with another {} (ECID {made_for:x}); what it read from that device may not fit this one", path.display(), device.name);
        if !std::io::stdin().is_terminal() || global.json {
            return Err(Error::new(Code::Refused, question).hint("start it from a terminal to confirm"));
        }
        super::term::forget_typed();
        eprint!("{question}. Start it anyway? [y/N] ");
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            return Err(Error::new(Code::Refused, "not started"));
        }
    }
    let entry = boot
        .chosen(args.entry.as_deref())
        .ok_or_else(|| match &args.entry {
            Some(id) => Error::new(Code::NotFound, format!("{} has no boot entry {id}", path.display())),
            None => Error::new(Code::NotFound, format!("{} has no boot entry: its install did not finish", path.display())),
        })?
        .clone();
    say(&format!("Starting {} from {}", if entry.title.is_empty() { &entry.id } else { &entry.title }, path.display()));
    event(serde_json::json!({"event": "disk-file", "path": path.display().to_string(), "entry": entry.id}));

    // The boot: the entry's kernel and tree, its initrd with the disk hook behind it.
    let (kernel, mut initramfs, tree) = disk_file::entry_files(&path, &entry)?;
    let (events, log) = std::sync::mpsc::channel();
    let mut options = Options::new(orchard_flow::App::Launcher);
    options.data = Some(data.clone());
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    options.boot = args.boot.clone().or(args.short.route().map(str::to_owned));
    if args.busy_cpu {
        orchard_runtime::flags::set_busy_cpu();
    }
    let executor = options.executor(events)?;
    executor.check_boot()?;
    let route = executor.boot_route(&device.board)?;
    if parked.is_none() && !matches!(route.ends.as_deref(), Some("m1n1" | "zimage")) {
        return Err(Error::new(Code::Unsupported, format!("starting from a disk file goes through m1n1; the {} route ends elsewhere", route.name)));
    }
    if let Some(orchard) = std::env::var("ORCHARD_VERSION").ok().as_deref().and_then(orchard_flow::Orchard::parse) {
        executor.set_orchard(&orchard);
    }
    let arm = catalog.board_chip(&board)?.architecture == "arm";
    // The early boot's add-on: made from the orchard checkout the data is,
    // as install makes it there (its tools then fit that checkout's layer),
    // else the published one.
    let local = match orchard_build::install_tools::is_checkout(&data) {
        true => Some(
            super::build::local_parts(global, Some(&device.board), None, true)
                .map_err(|(_, e)| e)?,
        ),
        false => None,
    };
    let tools = match local
        .as_ref()
        .and_then(|(parts, _)| parts.install_tools.as_ref())
    {
        Some(made) => {
            say(&format!("Early boot tools from {}", made.origin()));
            std::fs::read(&made.file)?
        }
        None => std::fs::read(executor.download(&executor.orchard_build(arm)?.install_tools)?)?,
    };
    // Read: the cache's lock goes, as the disk is served for hours.
    drop(local);
    // m1n1 paints the splash itself; a route that starts the kernel as it is
    // leaves it to the hook, which paints it once the display is up.
    let splash = match route.ends.as_deref() {
        Some("zimage") => disk_file::entry_splash(&path, &entry)?,
        _ => None,
    };
    let add_on = install_env::disk_add_on(&tools, ecid, splash.as_deref())?;
    initramfs.resize(initramfs.len().next_multiple_of(4), 0);
    initramfs.extend_from_slice(&add_on);
    let local_m1n1 = args.m1n1.as_deref().map(std::fs::read).transpose()?;
    let bootargs = entry.options.clone();
    let image = |m1n1: &[u8]| -> Result<Vec<u8>> {
        let m1n1 = local_m1n1.as_deref().unwrap_or(m1n1);
        let dtbs = [tree.as_slice()];
        let linux = pack::Linux { kernel: &kernel, dtbs: &dtbs, initramfs: Some(&initramfs), bootargs: Some(&bootargs), logo: None };
        Ok(pack::m1n1(m1n1, Some(&linux))?)
    };
    if route.ends.as_deref() == Some("zimage") {
        // A route that takes them as they are (zimage::boot).
        let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
        let linux = orchard_runtime::zimage::Linux { kernel: &kernel, tree: &tree, initramfs: &initramfs, bootargs: Some(&bootargs) };
        let mut said = |line: &str| say(line);
        orchard_runtime::zimage::boot(&route.name, &catalog, &store, &device.board, &mut session, &linux, &mut said)?;
    } else if parked.is_some() {
        // The entry's kernel, tree and initrd through the proxy.
        let deadline = orchard_device::deadline::Deadline::after(Duration::from_secs(300));
        let compressed = kernel.starts_with(&[0x1f, 0x8b]);
        orchard_runtime::proxy_linux::start(&mut session, &deadline, &say, &kernel, compressed, &tree, &initramfs, Some(&bootargs))?;
    } else if route.name == "ibss" {
        orchard_runtime::ibss::start(&executor, &mut session, &device.board, None, image)?;
    } else {
        let published = match &local_m1n1 {
            Some(_) => Vec::new(),
            None => std::fs::read(executor.download(&executor.orchard_tools()?.m1n1)?)?,
        };
        orchard_runtime::chain::start_image(&executor, &mut session, &device.board, &image(&published)?)?;
    }
    drop(session);
    drop(executor);
    drop(log);

    // Serving, until the system shuts down: through dropped links and replugs.
    say("Started. Its disk is this file: keep this running until the system shuts down.");
    // A sleeping computer takes the system's disk away: idle sleep waits until it shuts down.
    let awake = disk_file::Awake::hold("Serving a running system's disk (orchard launch --disk)");
    if awake.held() {
        say("This computer stays awake while it serves the disk");
    } else {
        say("This computer may still go to sleep, which pauses the system until it wakes");
    }
    // SAFETY: installs a handler that only touches an atomic and _exit.
    unsafe {
        libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t);
    }
    let stop = AtomicBool::new(false);
    let served_from = Instant::now();
    let warned = AtomicBool::new(false);
    std::thread::scope(|scope| -> Result<()> {
        let serving = scope.spawn(|| {
            disk_file::serve_running(ecid, &path, &stop, &|now| match now {
                Serving::Connected => {
                    event(serde_json::json!({"event": "disk-served"}));
                    say("The system has its disk");
                }
                Serving::Waiting => {
                    event(serde_json::json!({"event": "disk-waiting"}));
                    say("The connection dropped: the system waits for its disk. Plug the cable back in");
                }
            })
        });
        while !serving.is_finished() {
            if INTERRUPTS.load(Ordering::SeqCst) == 1 && !warned.swap(true, Ordering::SeqCst) {
                say("The system's disk is served from here: shut the system down first. Ctrl-C again stops anyway, like pulling the power.");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        serving.join().map_err(|_| Error::new(Code::Io, "serving the disk stopped unexpectedly"))?
    })?;
    drop(awake);
    Ok(Ended { file: path.display().to_string(), entry: entry.id, board: board.name, seconds: served_from.elapsed().as_secs_f64() }.into())
}
