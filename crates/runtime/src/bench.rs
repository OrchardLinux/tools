//! Boot Test: the boot chain as single actions, each started by hand. An
//! action does one thing to the device and says what it did and what came
//! of it into the run log. Nothing follows by itself: no retry, no reset,
//! no wait for the next stage, no fix for a refused open. The window (the
//! app crate's `boot_test`) shows the run log and what USB shows, and
//! decides nothing either.
//!
//! The steps of the chain run on one thread that owns the session and the
//! files (`Bench`); what can be pressed at any time (a port switched off
//! and on, a device reset, a note) runs beside it and opens the device by
//! itself, as another program would.
use orchard_boards::catalog::{Catalog, Chip};
use orchard_boards::firmware_build::Boot;
use orchard_boards::{boot_firmware, pack};
use orchard_cache::store::Store;
use orchard_cache::{runlog, Code, Error, Result};
use orchard_device::gaster::Executable;
use orchard_device::host::{Connect, PongoShell, RecoveryMode};
use orchard_device::select::Selector;
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_usb::{Device, Host, Kind, Mode, Sent};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SYSFS: &str = "/sys/bus/usb/devices";

/// One line into the run log, which is the tool's one log.
pub fn say(source: &str, text: &str) {
    runlog::line(source, text);
}

fn text(e: &Error) -> String {
    match &e.hint {
        Some(hint) => format!("{} ({hint})", e.message),
        None => e.message.clone(),
    }
}

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::NotFound, message.into())
}

/// The device's mode as the tool names it, with the boot ROM's mark in DFU.
pub fn mode_label(device: &Device) -> String {
    match device.mode {
        Mode::Dfu => format!("DFU, pwned: {}", device.identity.pwned.as_deref().unwrap_or("--")),
        Mode::Normal => "iOS".to_owned(),
        Mode::Recovery => "recovery".to_owned(),
        Mode::Pongo => "Pongo".to_owned(),
        Mode::M1n1 => "m1n1".to_owned(),
        Mode::Linux => "Orchard Linux".to_owned(),
        Mode::Brom => "MediaTek boot ROM".to_owned(),
        Mode::Preloader => "MediaTek preloader".to_owned(),
        Mode::Fastboot => "fastboot".to_owned(),
        Mode::SamsungDownload => "Samsung download mode".to_owned(),
    }
}

/// Whether this account may open the device's USB node (Linux).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Open,
    Denied,
    /// No node: the device is between stages, or gone.
    Absent,
    /// This system has no such permission to look at.
    NotChecked,
}

#[cfg(target_os = "linux")]
pub fn access(location: &str) -> Access {
    if location.is_empty() || location.contains('/') || location.starts_with("0x") {
        return Access::Absent;
    }
    let read = |name: &str| std::fs::read_to_string(Path::new(SYSFS).join(location).join(name)).ok()?.trim().parse::<u32>().ok();
    let (Some(bus), Some(dev)) = (read("busnum"), read("devnum")) else { return Access::Absent };
    let node = std::path::PathBuf::from(format!("/dev/bus/usb/{bus:03}/{dev:03}"));
    match std::fs::OpenOptions::new().read(true).write(true).open(node) {
        Ok(_) => Access::Open,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Access::Denied,
        Err(_) => Access::Absent,
    }
}

#[cfg(not(target_os = "linux"))]
pub fn access(_location: &str) -> Access {
    Access::NotChecked
}

/// The kernel drivers bound to the device or its interfaces (Linux), other
/// than the plain USB device driver: `apple-mfi-fastcharge`, or `usbfs` for
/// an interface a program has claimed.
#[cfg(target_os = "linux")]
pub fn drivers(location: &str) -> Vec<String> {
    let mut found = Vec::new();
    if location.is_empty() || location.contains('/') || location.starts_with("0x") {
        return found;
    }
    let driver = |dir: &Path| std::fs::read_link(dir.join("driver")).ok()?.file_name()?.to_str().map(str::to_owned);
    let device = Path::new(SYSFS).join(location);
    if let Some(name) = driver(&device).filter(|n| n != "usb") {
        found.push(name);
    }
    let interfaces = format!("{location}:");
    if let Ok(entries) = std::fs::read_dir(&device) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&interfaces) {
                if let Some(name) = driver(&entry.path()).filter(|n| !found.contains(n)) {
                    found.push(name);
                }
            }
        }
    }
    found
}

#[cfg(not(target_os = "linux"))]
pub fn drivers(_location: &str) -> Vec<String> {
    Vec::new()
}

/// The programs that have the device at `location` open, other than this
/// one (orchard_usb::holders).
pub fn programs(location: &str) -> Vec<(u32, String)> {
    orchard_usb::holders(location)
}

/// Asks the program with process number `pid` to quit (the signal a quit
/// from its menu ends in). Its unsaved work is its own to ask about.
pub fn quit_program(pid: u32, name: &str) {
    say("you", &format!("> Quit {name} (pid {pid})"));
    // SAFETY: only a signal to a process number.
    match unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } {
        0 => say("ok", &format!("Quit {name}: asked to quit; whether it let go of the device shows when it is gone from the list")),
        _ => say("failed", &format!("Quit {name}: {}", std::io::Error::last_os_error())),
    }
}

/// What USB shows of Apple devices, said into the log whenever it changes.
/// Looking opens nothing and sends nothing.
#[derive(Default)]
pub struct Watch {
    seen: Vec<Device>,
    error: Option<String>,
    /// When the device at a location left, for how long it was away.
    left: Vec<(String, Instant)>,
}

fn same(a: &Device, b: &Device) -> bool {
    a.location == b.location && a.mode == b.mode && a.address == b.address && a.identity.pwned == b.identity.pwned
}

impl Watch {
    pub fn new() -> Watch {
        Watch::default()
    }

    /// The Apple devices connected now. A device that enumerated again in
    /// the same mode counts as left and appeared.
    pub fn look(&mut self) -> Vec<Device> {
        let now: Vec<Device> = match orchard_usb::list() {
            Ok(all) => {
                self.error = None;
                all.into_iter().filter(orchard_usb::apple_device).collect()
            }
            Err(e) => {
                let message = e.to_string();
                if self.error.as_deref() != Some(&message) {
                    say("usb", &format!("could not list USB devices: {message}"));
                    self.error = Some(message);
                }
                return self.seen.clone();
            }
        };
        for old in &self.seen {
            if !now.iter().any(|d| same(d, old)) {
                say("usb", &format!("device left: {} · nothing at {}", mode_label(old), old.location));
                self.left.retain(|(location, _)| *location != old.location);
                self.left.push((old.location.clone(), Instant::now()));
            }
        }
        for new in &now {
            if self.seen.iter().any(|d| same(d, new)) {
                continue;
            }
            let away = self.left.iter().find(|(location, _)| *location == new.location).map(|(_, at)| at.elapsed());
            self.left.retain(|(location, _)| *location != new.location);
            let name = new.product.as_deref().map(|p| format!(" · {p}")).unwrap_or_default();
            let away = away.map(|a| format!(" · {:.1} s after it left", a.as_secs_f64())).unwrap_or_default();
            say("usb", &format!("device appeared: {} at {}{name}{away}", mode_label(new), new.location));
            if new.approval_pending {
                say("usb", "macOS holds the device back until Allow is clicked on its accessory prompt");
            }
            match access(&new.location) {
                Access::Open => say("usb", "this account may open the device"),
                Access::Denied => say("usb", "this account may not open the device: its USB node is root-only (no permission)"),
                Access::Absent | Access::NotChecked => {}
            }
            let drivers = drivers(&new.location);
            if !drivers.is_empty() {
                say("usb", &format!("kernel drivers on the device: {}", drivers.join(", ")));
            }
        }
        self.seen = now.clone();
        now
    }
}

/// A step of the gaster chain, in the order the route takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The chain's files for the device's board: nothing is sent to the device.
    Prepare,
    Exploit,
    Keys,
    Clear,
    Ibss,
    Ibec,
    DeviceTree,
    TrustCache,
    M1n1,
    Start,
    /// The Pongo chain: an outside program's exploit and Pongo in one run.
    Run(Program),
    PongoSend,
    PongoStart,
}

/// The chain the steps belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chain {
    /// gaster, the patched iBSS (and iBEC), the patched iBoot, m1n1.
    Gaster,
    /// One of the outside programs into Pongo, then m1n1.
    Pongo(Program),
}

/// The outside programs that enter the boot ROM and load Pongo: the same
/// thing four times, as their makers publish them. Each is the installer's
/// own pinned file, fetched through the cache as the installer fetches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Palera1n3,
    Palera1n2,
    Checkra1n012,
    Checkra1n1337,
}

impl Program {
    pub const ALL: [Program; 4] = [Program::Palera1n3, Program::Palera1n2, Program::Checkra1n012, Program::Checkra1n1337];

    pub fn label(self) -> &'static str {
        match self {
            Program::Palera1n3 => "palera1n 3",
            Program::Palera1n2 => "palera1n 2.4",
            Program::Checkra1n012 => "checkra1n 0.12.x",
            Program::Checkra1n1337 => "checkra1n 0.1337.x",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Program::Palera1n3 | Program::Palera1n2 => "palera1n",
            Program::Checkra1n012 | Program::Checkra1n1337 => "checkra1n",
        }
    }

    /// The pinned file for this computer and the release it is from: the
    /// one list of pins (orchard_flow::assets).
    fn pin(self) -> Option<(&'static orchard_flow::assets::Pin, &'static str)> {
        use orchard_flow::assets::{checkra1n_jailbreak_pin, checkra1n_pin, palera1n_2_pin, palera1n_pin, CHECKRA1N_JAILBREAK_RELEASE, CHECKRA1N_RELEASE, PALERA1N_2_RELEASE, PALERA1N_RELEASE};
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        match self {
            Program::Palera1n3 => palera1n_pin(os, arch).map(|p| (p, PALERA1N_RELEASE)),
            Program::Palera1n2 => palera1n_2_pin(os, arch).map(|p| (p, PALERA1N_2_RELEASE)),
            Program::Checkra1n012 => checkra1n_jailbreak_pin(os, arch).map(|p| (p, CHECKRA1N_JAILBREAK_RELEASE)),
            Program::Checkra1n1337 => checkra1n_pin(os, arch).map(|p| (p, CHECKRA1N_RELEASE)),
        }
    }

    /// What the program is started with to load `pongo`: the installer's
    /// arguments. Both checkra1n versions get the same ones, so a
    /// difference between them is not one of arguments: both list every
    /// switch here in their help, and `-c` (the command line, where a build
    /// also has a window) is ignored by the newer one.
    fn args(self, pongo: &Path) -> Vec<std::ffi::OsString> {
        let switches: &[&str] = match self {
            Program::Palera1n3 | Program::Palera1n2 => &["-p", "-k"],
            Program::Checkra1n1337 | Program::Checkra1n012 => &["-c", "-E", "-p", "-v", "-n", "-k"],
        };
        switches.iter().map(Into::into).chain([pongo.as_os_str().to_owned()]).collect()
    }
}

impl Chain {
    pub fn label(self) -> &'static str {
        match self {
            Chain::Gaster => "gaster → iBSS → m1n1",
            Chain::Pongo(_) => "Pongo → m1n1",
        }
    }
}

impl Step {
    pub const ALL: [Step; 10] = [Step::Prepare, Step::Exploit, Step::Keys, Step::Clear, Step::Ibss, Step::Ibec, Step::DeviceTree, Step::TrustCache, Step::M1n1, Step::Start];

    pub fn label(self) -> &'static str {
        match self {
            Step::Prepare => "Prepare files",
            Step::Exploit => "Run exploit",
            Step::Keys => "Unwrap keys",
            Step::Clear => "Clear DFU state",
            Step::Ibss => "Send patched iBSS",
            Step::Ibec => "Send patched iBEC",
            Step::DeviceTree => "Send device tree",
            Step::TrustCache => "Send trust cache",
            Step::M1n1 => "Send m1n1",
            Step::Start | Step::PongoStart => "Start m1n1",
            Step::Run(Program::Palera1n3) => "Run palera1n 3",
            Step::Run(Program::Palera1n2) => "Run palera1n 2.4",
            Step::Run(Program::Checkra1n012) => "Run checkra1n 0.12.x",
            Step::Run(Program::Checkra1n1337) => "Run checkra1n 0.1337.x",
            Step::PongoSend => "Send m1n1 to Pongo",
        }
    }
}

/// Whether a step can be pressed now.
#[derive(Debug, Clone, PartialEq)]
pub enum Ready {
    Now,
    /// Done, in so many seconds.
    Done(f64),
    /// Not now, and what it waits for.
    Needs(&'static str),
}

enum Command {
    Step(Step, Device),
    StartOver,
}

struct Shared {
    running: AtomicBool,
    busy_cpu: AtomicBool,
    /// Stop was pressed: an outside program a step runs is ended.
    stop: AtomicBool,
    done: Mutex<Vec<(Step, f64)>>,
    /// Whether the chip loads an iBEC, once the board is known.
    two_stage: Mutex<Option<bool>>,
    /// Whether the firmware's keys have to be unwrapped on the device, once
    /// the files are prepared: only then is there such a step.
    needs_keys: Mutex<Option<bool>>,
    /// The patched iBoot is built: by Prepare files where the keys are on
    /// this computer, else by Unwrap keys.
    built: AtomicBool,
    /// gaster's timing in ms: a request's timeout, and the least and the
    /// most an attempt waits before its abort. gaster's own to begin with.
    timing: Mutex<[u32; 3]>,
    /// The step that runs now.
    current: Mutex<Option<Step>>,
    /// The load that Busy CPU keeps up, from the switch on to the switch off.
    load: Mutex<Option<crate::busy::Busy>>,
    /// The device's board once the files are prepared: its name as people
    /// know it, and its board name.
    board: Mutex<Option<(String, String)>>,
}

/// gaster's own timing.
pub const GASTER_TIMING: [u32; 3] = [5, 0, 5];

/// The timing the installer runs gaster with on this system, which a run
/// here starts from: gaster's own, but on Linux no wait before the abort
/// (orchard_device's host: with a wait most transfers go out whole there,
/// and the device leaves DFU mode).
pub fn orchard_timing() -> [u32; 3] {
    match cfg!(target_os = "linux") {
        true => [5, 0, 0],
        false => GASTER_TIMING,
    }
}

/// The chain's steps, one at a time, on a thread of their own.
#[derive(Clone)]
pub struct Bench {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    cache: std::path::PathBuf,
}

/// What the steps keep between presses.
#[derive(Default)]
struct Work {
    session: Option<Session<Host>>,
    files: Option<Files>,
    /// The patched iBoot's connection, kept open from the device tree to
    /// the start: what it was sent belongs to that connection.
    recovery: Option<Box<dyn RecoveryMode>>,
    /// Pongo's connection, kept from the upload to the start, as the route
    /// does both on one.
    pongo: Option<Box<dyn PongoShell>>,
}

struct Files {
    chip: Chip,
    m1n1: Vec<u8>,
    stub: Vec<u8>,
    prepared: Option<boot_firmware::Prepared>,
    images: Option<boot_firmware::Images>,
    restore: Option<pack::Restore>,
    worker: Option<Executable>,
}

impl Bench {
    /// Starts the steps' thread. `executor` fetches what the chain is built
    /// from (m1n1, the firmware, gaster's worker).
    pub fn start(executor: crate::exec::Executor) -> Bench {
        let (commands, received) = channel();
        let shared = Arc::new(Shared { running: AtomicBool::new(false), busy_cpu: AtomicBool::new(false), stop: AtomicBool::new(false), done: Mutex::new(Vec::new()), two_stage: Mutex::new(None), needs_keys: Mutex::new(None), built: AtomicBool::new(false), timing: Mutex::new(orchard_timing()), current: Mutex::new(None), load: Mutex::new(None), board: Mutex::new(None) });
        let theirs = shared.clone();
        let cache = executor.cache().to_owned();
        std::thread::spawn(move || {
            let mut work = Work::default();
            for command in received {
                match command {
                    Command::StartOver => {
                        work = Work::default();
                        theirs.done.lock().expect("done lock").clear();
                        *theirs.two_stage.lock().expect("stage lock") = None;
                        *theirs.needs_keys.lock().expect("keys lock") = None;
                        theirs.built.store(false, Ordering::SeqCst);
                        say("bench", "started over: no step counts as done, and the device is let go");
                    }
                    Command::Step(step, device) => {
                        theirs.stop.store(false, Ordering::SeqCst);
                        // Another run of the program starts the Pongo chain anew.
                        if matches!(step, Step::Run(_)) {
                            work.pongo = None;
                            theirs.done.lock().expect("done lock").retain(|(s, _)| !matches!(s, Step::Run(_) | Step::PongoSend | Step::PongoStart));
                        }
                        let started = Instant::now();
                        let mut run = || run_step(&executor, &theirs, &mut work, step, &device);
                        // Busy CPU covers the step: its thread, and the tool
                        // it starts, on one core, the other cores loaded.
                        // Busy CPU keeps the other cores loaded from its
                        // switch on; here the step, and the tool it starts,
                        // goes on the one core left, where the system can.
                        let result = match theirs.busy_cpu.load(Ordering::SeqCst).then(crate::busy::split).flatten() {
                            Some(cores) => crate::busy::on_core(cores, run),
                            None => run(),
                        };
                        let seconds = started.elapsed().as_secs_f64();
                        match result {
                            Ok(note) => {
                                say("ok", &format!("{}: {note} · {seconds:.1} s", step.label()));
                                theirs.done.lock().expect("done lock").push((step, seconds));
                            }
                            Err(e) => say("failed", &format!("{}: {} · {seconds:.1} s", step.label(), text(&e))),
                        }
                    }
                }
                *theirs.current.lock().expect("current lock") = None;
                theirs.running.store(false, Ordering::SeqCst);
            }
        });
        Bench { commands, shared, cache }
    }

    /// gaster's timing for the exploit runs from now on.
    pub fn timing(&self) -> [u32; 3] {
        *self.shared.timing.lock().expect("timing lock")
    }

    /// Sets gaster's timing, kept within what its worker takes: a request
    /// of 1 to 1000 ms, and the waits before an abort within it, the least
    /// not over the most.
    pub fn set_timing(&self, [request, least, most]: [u32; 3]) {
        let request = request.clamp(1, 1000);
        let most = most.min(request);
        let timing = [request, least.min(most), most];
        // Not a line of its own: the exploit's line names the timing it ran
        // with, and gaster prints it too.
        *self.shared.timing.lock().expect("timing lock") = timing;
    }

    /// Orchard's cache, where what the chains are built from is kept.
    pub fn cache(&self) -> &Path {
        &self.cache
    }

    pub fn running(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst)
    }

    /// The board the files were prepared for: its display name and its name.
    pub fn board(&self) -> Option<(String, String)> {
        self.shared.board.lock().expect("board lock").clone()
    }

    /// The step that runs now: its button is the one that stops it.
    pub fn running_step(&self) -> Option<Step> {
        *self.shared.current.lock().expect("current lock")
    }

    /// Starts `step` on `device` as it is listed now, under `settings` (the
    /// cable and the switches, as the window has them): they go into the
    /// step's own line, so a part of the log still says what it ran with.
    /// Does nothing while another step runs.
    pub fn run(&self, step: Step, device: &Device, settings: &str) {
        if self.shared.running.swap(true, Ordering::SeqCst) {
            return;
        }
        say("you", &format!("> {} · {settings} · device: {} at {}", step.label(), mode_label(device), device.location));
        *self.shared.current.lock().expect("current lock") = Some(step);
        let _ = self.commands.send(Command::Step(step, device.clone()));
    }

    /// Ends the tool a step runs now (gaster's worker): the step fails with
    /// "tool stopped". A step that is in a USB transfer of ours ends when
    /// that transfer does.
    pub fn stop(&self) {
        say("you", "> Stop");
        self.shared.stop.store(true, Ordering::SeqCst);
        orchard_device::host::stop_tool();
    }

    /// Forgets what was done and lets go of the device.
    pub fn start_over(&self) {
        if self.shared.running.swap(true, Ordering::SeqCst) {
            return;
        }
        say("you", "> Start over");
        let _ = self.commands.send(Command::StartOver);
    }

    pub fn busy_cpu(&self) -> bool {
        self.shared.busy_cpu.load(Ordering::SeqCst)
    }

    /// Busy CPU for the steps started from now on. Whether this system can
    /// do it is `busy::split`.
    pub fn set_busy_cpu(&self, on: bool) {
        say("you", &format!("> Busy CPU: {}", if on { "on" } else { "off" }));
        self.shared.busy_cpu.store(on, Ordering::SeqCst);
        let mut load = self.shared.load.lock().expect("load lock");
        if let Some(busy) = load.take() {
            busy.finish();
            say("bench", "busy CPU: the load is off");
        }
        if on {
            // From now until the switch is off, whatever runs meanwhile.
            let (cores, pinned) = match crate::busy::split() {
                Some((core, others)) => (others, format!("every core but {core}, which the steps run on")),
                None => ((0..std::thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1).max(1)).collect(), "this system cannot give the steps a core of their own".to_owned()),
            };
            say("bench", &format!("busy CPU: {} threads kept busy from now on; {pinned}", cores.len()));
            *load = Some(crate::busy::Busy::start(&cores));
        }
    }

    /// The chain's steps for `device` as USB shows it, each with whether it
    /// can be pressed. The iBEC step is left out on a chip that loads none.
    pub fn steps(&self, device: Option<&Device>, chain: Chain) -> Vec<(Step, Ready)> {
        let done = self.shared.done.lock().expect("done lock").clone();
        let two_stage = self.shared.two_stage.lock().expect("stage lock").unwrap_or(true);
        let running = self.running();
        let mode = device.map(|d| d.mode);
        let mark = device.and_then(|d| d.identity.pwned.as_deref());
        let did = |step: Step| done.iter().rev().find(|(s, _)| *s == step).map(|(_, seconds)| *seconds);
        let before_recovery = if two_stage { Step::Ibec } else { Step::Ibss };
        let needs_keys = *self.shared.needs_keys.lock().expect("keys lock");
        let built = self.shared.built.load(Ordering::SeqCst);
        let says_board = device.is_some_and(|d| d.identity.chip.is_some() && d.identity.board_id.is_some());
        let listed: Vec<Step> = match chain {
            Chain::Gaster => Step::ALL.into_iter().filter(|step| (two_stage || *step != Step::Ibec) && (needs_keys == Some(true) || *step != Step::Keys)).collect(),
            Chain::Pongo(program) => vec![Step::Run(program), Step::PongoSend, Step::PongoStart],
        };
        listed
            .into_iter()
            .map(|step| {
                // The program can be run again whenever the device is in DFU
                // mode: some setups take two runs, and each is its own press.
                let again = matches!(step, Step::Run(_)) && mode == Some(Mode::Dfu);
                if let Some(seconds) = did(step).filter(|_| !again) {
                    return (step, Ready::Done(seconds));
                }
                let needs = match step {
                    Step::Prepare => (!says_board).then_some("needs a device that says its chip and board (DFU or recovery)"),
                    Step::Exploit if did(Step::Prepare).is_none() => Some("needs the files prepared"),
                    Step::Exploit => match (mode, mark) {
                        (Some(Mode::Dfu), None) if did(Step::Ibss).is_none() => None,
                        (Some(Mode::Dfu), Some("gaster")) => Some("already pwned: gaster"),
                        _ => Some("needs DFU, pwned: --"),
                    },
                    Step::Keys if did(Step::Prepare).is_none() => Some("needs the files prepared"),
                    Step::Keys => match (mode, mark) {
                        (Some(Mode::Dfu), Some("gaster")) => None,
                        _ => Some("needs DFU, pwned: gaster"),
                    },
                    Step::Clear if !built => Some(if needs_keys == Some(true) { "needs keys" } else { "needs the files prepared" }),
                    Step::Ibss if did(Step::Clear).is_none() => Some("needs a cleared DFU state"),
                    Step::Clear | Step::Ibss => (mode != Some(Mode::Dfu)).then_some("needs DFU"),
                    Step::Ibec if did(Step::Ibss).is_none() => Some("needs the iBSS sent"),
                    Step::Ibec => (mode != Some(Mode::Dfu) || mark.is_some()).then_some("needs the iBSS running (DFU, pwned: --)"),
                    Step::DeviceTree if did(before_recovery).is_none() => Some("needs patched iBoot in recovery"),
                    Step::TrustCache if did(Step::DeviceTree).is_none() => Some("needs the device tree sent"),
                    Step::M1n1 if did(Step::TrustCache).is_none() => Some("needs the trust cache sent"),
                    Step::Start if did(Step::M1n1).is_none() => Some("needs m1n1 sent"),
                    Step::DeviceTree | Step::TrustCache | Step::M1n1 | Step::Start => (mode != Some(Mode::Recovery)).then_some("needs recovery"),
                    Step::Run(_) => match mode {
                        Some(Mode::Dfu) => None,
                        Some(Mode::Pongo) => Some("Pongo is up"),
                        _ => Some("needs DFU"),
                    },
                    Step::PongoStart if did(Step::PongoSend).is_none() => Some("needs m1n1 sent"),
                    Step::PongoSend | Step::PongoStart => (mode != Some(Mode::Pongo)).then_some("needs Pongo on USB"),
                };
                match needs {
                    Some(what) => (step, Ready::Needs(what)),
                    None if running => (step, Ready::Needs("a step is running")),
                    None => (step, Ready::Now),
                }
            })
            .collect()
    }
}

fn number(value: Option<&str>, what: &str) -> Result<u32> {
    let value = value.ok_or_else(|| fail(format!("the device does not say its {what}")))?;
    u32::from_str_radix(value.trim_start_matches("0x"), 16).map_err(|_| fail(format!("the device's {what} is not a number: {value}")))
}

/// The files of the chain for the device's board, made once: nothing here
/// touches the device.
fn files<'a>(executor: &crate::exec::Executor, shared: &Shared, slot: &'a mut Option<Files>, device: &Device) -> Result<&'a mut Files> {
    if slot.is_none() {
        say("bench", "getting m1n1 and the board's firmware (downloads on first use; the device is not touched)");
        let catalog = Catalog::open(&executor.data()?)?;
        let board = catalog.board_for(number(device.identity.chip.as_deref(), "chip")?, number(device.identity.board_id.as_deref(), "board")?)?;
        let chip = catalog.board_chip(&board)?;
        if chip.image_format == "img3" {
            return Err(fail("Boot Test does not have the 32-bit chips' steps yet"));
        }
        if !chip.entry.is_empty() {
            return Err(fail(format!("this chip's boot ROM is entered by a {} board, not by gaster", chip.entry)));
        }
        let store = Store::open(Some(executor.cache()))?;
        let two_stage = pack::two_stage(&chip);
        let m1n1 = std::fs::read(executor.orchard_file("m1n1-idevice.macho")?)?;
        let stub = if two_stage { std::fs::read(executor.orchard_file("monitor-stub.macho")?)? } else { Vec::new() };
        let plan = boot_firmware::Plan::new(&catalog, &board, Some("iboot"))?;
        let prepared = plan.prepare(&board, &store, &Boot { chain: Some("iboot"), keys: None, im4m: None })?;
        prepared.check_restore(&m1n1, two_stage.then_some(&stub[..]))?;
        prepared.check_acquisition()?;
        say("bench", &format!("board {}: {}the firmware's keys {}", board.name, if two_stage { "loads an iBEC; " } else { "" }, if prepared.needs_device() { "have to be unwrapped on the device" } else { "are on this computer" }));
        *shared.two_stage.lock().expect("stage lock") = Some(two_stage);
        *shared.board.lock().expect("board lock") = Some((board.display_name.clone(), board.name.clone()));
        *shared.needs_keys.lock().expect("keys lock") = Some(prepared.needs_device());
        *slot = Some(Files { chip, m1n1, stub, prepared: Some(prepared), images: None, restore: None, worker: None });
    }
    Ok(slot.as_mut().expect("the files were just made"))
}

/// The session on the device, found again as USB lists it now: each stage
/// is a new device there.
fn session<'a>(slot: &'a mut Option<Session<Host>>, device: &Device) -> Result<&'a mut Session<Host>> {
    if slot.as_ref().is_some_and(|s| device.identity.ecid.is_some() && s.identity().ecid.is_some() && s.identity().ecid != device.identity.ecid) {
        say("bench", "another device than before: the session starts anew");
        *slot = None;
    }
    if slot.is_none() {
        let selector = Selector { ecid: device.identity.ecid.clone(), location: Some(device.location.clone()), mode: Some(device.mode), ..Default::default() };
        *slot = Some(Session::start(Host, &selector, None)?);
    }
    let session = slot.as_mut().expect("the session was just started");
    session.wait_for(device.mode, Duration::from_secs(2))?;
    Ok(session)
}

fn worker<'a>(executor: &crate::exec::Executor, files: &'a mut Files) -> Result<&'a Executable> {
    if files.worker.is_none() {
        say("bench", "fetching gaster's worker");
        files.worker = Some(Host.gaster_worker(&Store::open(Some(executor.cache()))?)?);
    }
    Ok(files.worker.as_ref().expect("the worker was just fetched"))
}

fn acknowledged(sent: Sent, command: &str) -> Result<()> {
    match sent {
        Sent::Acknowledged => Ok(()),
        Sent::Unconfirmed => Err(Error::new(Code::Usb, format!("recovery {command} was not acknowledged"))),
    }
}

/// One step, and only that step. Ok is what to say about it.
fn run_step(executor: &crate::exec::Executor, shared: &Shared, work: &mut Work, step: Step, device: &Device) -> Result<String> {
    let minute = Duration::from_secs(60);
    let short = Duration::from_secs(10);
    let made = "the patched iBoot is not built yet: Prepare files (and Unwrap keys, where there is such a step) builds it";
    match step {
        Step::Prepare => {
            let files = files(executor, shared, &mut work.files, device)?;
            worker(executor, files)?;
            let prepared = files.prepared.as_ref().ok_or_else(|| fail("the files are prepared already"))?;
            if prepared.needs_device() {
                return Ok("m1n1, the firmware and gaster's worker are here; the firmware's keys are not, so Unwrap keys has the device unwrap them after the exploit".to_owned());
            }
            // The keys are on this computer: the patched iBoot can be built now.
            let images = files.prepared.take().expect("it was just looked at").finish(&Store::open(Some(executor.cache()))?)?;
            files.restore = Some(pack::restore(&files.chip, &images, &files.m1n1, &files.stub)?);
            files.images = Some(images);
            shared.built.store(true, Ordering::SeqCst);
            Ok("m1n1, the firmware and gaster's worker are here; the firmware's keys are on this computer, and the patched iBoot is built".to_owned())
        }
        Step::Exploit => {
            let files = work.files.as_mut().ok_or_else(|| fail("the files are not prepared"))?;
            worker(executor, files)?;
            let worker = files.worker.as_ref().expect("the worker was just fetched");
            let session = session(&mut work.session, device)?;
            // The worker reads its timing from these; set, the installer's
            // own Linux value is not put in their place.
            let timing = *shared.timing.lock().expect("timing lock");
            for (name, value) in ["ORCHARD_GASTER_USB_TIMEOUT", "ORCHARD_GASTER_ABORT_MIN", "ORCHARD_GASTER_ABORT_MAX"].into_iter().zip(timing) {
                std::env::set_var(name, value.to_string());
            }
            say("bench", "gaster's worker runs until it is in, the device leaves DFU mode, or Stop (an hour at most)");
            session.gaster_within(None, worker, Duration::from_secs(3600))?;
            Ok(format!("the device is in {}", mode_label(session.device())))
        }
        Step::Keys => {
            let files = work.files.as_mut().ok_or_else(|| fail("the files are not prepared"))?;
            let mut prepared = files.prepared.take().ok_or_else(|| fail("the keys are done already"))?;
            worker(executor, files)?;
            let worker = files.worker.as_ref().expect("the worker was just fetched");
            let session = session(&mut work.session, device)?;
            if let Err(e) = prepared.acquire(|bags| session.gaster_within(Some(bags), worker, Duration::from_secs(120))) {
                files.prepared = Some(prepared);
                return Err(e);
            }
            let images = prepared.finish(&Store::open(Some(executor.cache()))?)?;
            files.restore = Some(pack::restore(&files.chip, &images, &files.m1n1, &files.stub)?);
            files.images = Some(images);
            shared.built.store(true, Ordering::SeqCst);
            Ok("the device unwrapped the firmware's keys, and the patched iBoot is built".to_owned())
        }
        Step::Clear => {
            let session = session(&mut work.session, device)?;
            let mut dfu = session.dfu()?;
            // The one command, and nothing after it: no reset, no wait.
            match dfu.clear_status(short) {
                Ok(()) => Ok("CLRSTATUS sent, and the device answered".to_owned()),
                Err(e) if matches!(e.kind, Kind::Disconnected | Kind::Fault) => Ok(format!("CLRSTATUS sent; the device left USB before its answer ({e})")),
                Err(e) => Err(usb::error(e)),
            }
        }
        Step::Ibss | Step::Ibec => {
            let name = if step == Step::Ibss { "ibss.img4" } else { "ibec.img4" };
            let images = work.files.as_ref().and_then(|f| f.images.as_ref()).ok_or_else(|| fail(made))?;
            let image = pack::file(images, name)?;
            let session = session(&mut work.session, device)?;
            let mut dfu = session.dfu()?;
            // DFU's own upload: the blocks, the empty block, the status
            // reads and the reset that makes the boot ROM run the image.
            dfu.send(image, minute).map_err(usb::error)?;
            Ok(format!("{name} sent ({} bytes), with the DFU upload's own reset", image.len()))
        }
        Step::Run(program) => run_program(executor, shared, program),
        Step::PongoSend => {
            // m1n1 as the installer's Pongo route sends it, from the chosen Orchard.
            let m1n1 = std::fs::read(executor.download(&executor.orchard_tools()?.m1n1)?)?;
            let session = session(&mut work.session, device)?;
            let mut pongo = session.pongo()?;
            pongo.send(&m1n1, minute).map_err(usb::error)?;
            work.pongo = Some(pongo);
            Ok(format!("m1n1 sent to Pongo ({} bytes); this connection stays open for Start m1n1", m1n1.len()))
        }
        Step::PongoStart => {
            let mut pongo = work.pongo.take().ok_or_else(|| fail("Pongo's connection from Send m1n1 is gone: send m1n1 again"))?;
            // Pongo is gone once m1n1 runs: only USB shows whether it started.
            let sent = pongo.command("bootm", short).map_err(usb::error)?;
            Ok(format!("bootm sent ({})", sent.as_str()))
        }
        Step::DeviceTree | Step::TrustCache | Step::M1n1 | Step::Start => {
            let restore = work.files.as_ref().and_then(|f| f.restore.as_ref()).ok_or_else(|| fail(made))?;
            if work.recovery.is_none() {
                let session = session(&mut work.session, device)?;
                work.recovery = Some(session.recovery()?);
                say("bench", "opened the patched iBoot in recovery mode; this connection stays open until Start m1n1");
            }
            let recovery = work.recovery.as_mut().expect("the connection was just opened");
            let result = (|| match step {
                Step::DeviceTree => {
                    recovery.send(&restore.devicetree, minute).map_err(usb::error)?;
                    acknowledged(recovery.command("devicetree", short).map_err(usb::error)?, "devicetree")?;
                    Ok(format!("device tree sent ({} bytes) and taken", restore.devicetree.len()))
                }
                Step::TrustCache => {
                    recovery.send(&restore.trustcache, minute).map_err(usb::error)?;
                    acknowledged(recovery.command("firmware", short).map_err(usb::error)?, "firmware")?;
                    // What iBoot loads on iOS before the kernel, each as the trust cache.
                    for (name, image) in &restore.firmware {
                        recovery.send(image, minute).map_err(usb::error)?;
                        acknowledged(recovery.command("firmware", short).map_err(usb::error)?, "firmware")?;
                        say("bench", &format!("the {name} firmware sent ({} bytes) and taken", image.len()));
                    }
                    Ok(format!("trust cache sent ({} bytes) and taken", restore.trustcache.len()))
                }
                Step::M1n1 => {
                    recovery.send(&restore.kernelcache, Duration::from_secs(120)).map_err(usb::error)?;
                    Ok(format!("m1n1 sent as the restore kernel ({} bytes)", restore.kernelcache.len()))
                }
                _ => {
                    // iBoot is gone once m1n1 runs: only USB shows whether it started.
                    let sent = recovery.command("bootx", short).map_err(usb::error)?;
                    Ok(format!("bootx sent ({})", sent.as_str()))
                }
            })();
            if result.is_err() || step == Step::Start {
                work.recovery = None;
            }
            result
        }
    }
}

/// What an outside program wrote, as the lines that say something: its
/// messages, without the banner, the colours, and the date, level and source
/// line it puts around each (checkra1n writes those on a line of their own).
/// An error keeps its name. The program's whole output stays in its own log
/// file in the cache.
fn said_by_program(text: &str) -> String {
    let mut out = String::new();
    for raw in text.lines() {
        let line = crate::chain::strip_ansi(raw);
        let line = line.trim();
        let said = if line.is_empty() || line == "-" || line.starts_with('#') || line.starts_with("::") || line.starts_with("| - [") {
            continue;
        } else if let Some(message) = line.strip_prefix("| ---->") {
            message.trim().to_owned()
        } else if let Some((level, message)) = line.split_once(']').and_then(|(_, rest)| rest.trim_start().strip_prefix('<')).and_then(|rest| rest.split_once('>')) {
            let message = message.trim_start_matches(':').trim();
            if level == "Error" { format!("Error: {message}") } else { message.to_owned() }
        } else {
            line.to_owned()
        };
        if !said.is_empty() {
            out.push_str(&said);
            out.push('\n');
        }
    }
    out
}

/// One run of an outside program from DFU mode: its exploit and Pongo in one,
/// as it does them. Its own lines go into the log as it writes them; nothing
/// of ours runs beside it (no port reset, no second attempt, no time limit):
/// it ends by itself or with Stop.
fn run_program(executor: &crate::exec::Executor, shared: &Shared, program: Program) -> Result<String> {
    let (pin, release) = program.pin().ok_or_else(|| fail(format!("{} publishes no build for this computer", program.label())))?;
    say("bench", &format!("fetching {} through the cache ({release}/{})", program.label(), pin.asset));
    let path = executor.palera1n(pin, release)?;
    let pongo = executor.pongo_image()?;
    let args = program.args(&pongo);
    // An earlier run's program still running takes the device away at once.
    for line in crate::leftovers::stop(&executor.cache().join("tools")) {
        say("bench", &line);
    }
    let shown: Vec<String> = args.iter().map(|a| Path::new(a).file_name().map_or_else(|| a.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())).collect();
    say("bench", &format!("command: {} {}", program.name(), shown.join(" ")));
    let (log, log_path) = executor.log_file(program.name())?;
    let follow = crate::chain::Follow::start_with(log_path, program.label().to_owned(), said_by_program);
    // In a pseudo-terminal, so the program writes each line at once.
    let mut command = crate::terminal::command(&path, &args);
    // palera1n 3 runs as a command only when told to (on macOS it is an app).
    command.env("RA1N_CLI", "1");
    let mut child = match command.spawn(log, crate::terminal::Input::None) {
        Ok(child) => child,
        Err(e) => {
            follow.finish();
            return Err(e.into());
        }
    };
    let ended = loop {
        if shared.stop.swap(false, Ordering::SeqCst) {
            child.stop();
            break Err(fail(format!("{} stopped", program.label())));
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => break Err(e.into()),
        }
    };
    follow.finish();
    let status = ended?;
    match status.success() {
        true => Ok(format!("{} ended ({status}); the device's mode is what USB shows now", program.label())),
        false => Err(fail(format!("{} ended with {status}", program.label()))),
    }
}

/// The `disable` control of the port `location` hangs on, also when no
/// device is listed there: the hub's own entry for the port.
#[cfg(target_os = "linux")]
fn port_switch(location: &str) -> Option<std::path::PathBuf> {
    if let Some(control) = crate::replug::port_control(location, Path::new(SYSFS)) {
        return Some(control);
    }
    if location.is_empty() || location.contains('/') || location.starts_with("0x") {
        return None;
    }
    let port = match location.rsplit_once('.') {
        Some((hub, port)) => format!("{hub}:1.0/{hub}-port{port}"),
        None => {
            let (bus, port) = location.split_once('-')?;
            format!("{bus}-0:1.0/usb{bus}-port{port}")
        }
    };
    Some(Path::new(SYSFS).join(port).join("disable"))
}

/// Switches the USB port at `location` off and on again (Linux): the port,
/// not the device, so it also works when nothing answers there.
pub fn port_off_on(location: &str) {
    say("you", "> Port off and on");
    #[cfg(target_os = "linux")]
    {
        let Some(control) = port_switch(location) else {
            say("failed", &format!("Port off and on: no USB port to switch for {location}"));
            return;
        };
        let off = Duration::from_millis(500);
        let result = std::fs::write(&control, "1").and_then(|()| {
            std::thread::sleep(off);
            std::fs::write(&control, "0")
        });
        match result {
            Ok(()) => say("ok", &format!("Port off and on: {} off for {} ms and on again", control.display(), off.as_millis())),
            Err(e) => say("failed", &format!("Port off and on: {} could not be written ({e}); it takes Orchard's USB rule with the device in DFU mode, or admin rights", control.display())),
        }
    }
    #[cfg(not(target_os = "linux"))]
    say("failed", &format!("Port off and on: this system has no switch for the port ({location}); Linux only"));
}

/// A USB reset sent through the device, opened for it here, in whatever
/// mode it is.
pub fn reset_device(device: &Device) {
    say("you", &format!("> Reset device ({})", mode_label(device)));
    match orchard_usb::reset_device(device) {
        Ok(()) => say("ok", "Reset device: USB reset sent"),
        Err(e) => say("failed", &format!("Reset device: {e}{}", denied(&e))),
    }
}

/// Asks the device for its DFU status and state: a request to the device.
pub fn ask_dfu_state(device: &Device) {
    say("you", "> Ask DFU state");
    if device.mode != Mode::Dfu {
        say("failed", &format!("Ask DFU state: the device is in {}", mode_label(device)));
        return;
    }
    match orchard_usb::dfu::Dfu::open(device).and_then(|mut dfu| dfu.status(Duration::from_secs(5))) {
        Ok(status) => say("ok", &format!("DFU state asked (GETSTATUS): {} (state {}, status {})", status.state_name, status.state, status.status)),
        Err(e) => say("failed", &format!("Ask DFU state: {e}{}", denied(&e))),
    }
}

/// DFU's CLRSTATUS, sent through a connection opened for it here, and
/// nothing after it: the plain command, on any chain.
pub fn dfu_clear(device: &Device) {
    say("you", "> DFU clear");
    if device.mode != Mode::Dfu {
        say("failed", &format!("DFU clear: the device is in {}", mode_label(device)));
        return;
    }
    match orchard_usb::dfu::Dfu::open(device).and_then(|mut dfu| dfu.clear_status(Duration::from_secs(5))) {
        Ok(()) => say("ok", "DFU clear: CLRSTATUS sent, and the device answered"),
        Err(e) if matches!(e.kind, Kind::Disconnected | Kind::Fault) => say("ok", &format!("DFU clear: CLRSTATUS sent; the device left USB before its answer ({e})")),
        Err(e) => say("failed", &format!("DFU clear: {e}{}", denied(&e))),
    }
}

/// DFU's ABORT, sent through a connection opened for it here: the device
/// returns to idle.
pub fn dfu_abort(device: &Device) {
    say("you", "> DFU abort");
    if device.mode != Mode::Dfu {
        say("failed", &format!("DFU abort: the device is in {}", mode_label(device)));
        return;
    }
    match orchard_usb::dfu::Dfu::open(device).and_then(|mut dfu| dfu.abort(Duration::from_secs(5))) {
        Ok(()) => say("ok", "DFU abort: ABORT sent, and the device answered"),
        Err(e) => say("failed", &format!("DFU abort: {e}{}", denied(&e))),
    }
}

fn denied(e: &orchard_usb::Error) -> &'static str {
    match e.kind {
        Kind::Denied => " · no permission to open the device",
        Kind::Busy => " · another program has the device",
        _ => "",
    }
}

/// Restarts the device into recovery mode: from iOS as the computer it
/// trusts; from Orchard Linux by switching iBoot's auto-boot off there and
/// restarting it (orchard_remote::recovery), with `cache` for its SSH
/// setup. After the second, auto-boot stays off until Back to iOS switches
/// it on: nothing here does that by itself.
pub fn go_to_recovery(device: &Device, cache: &Path) {
    say("you", "> Go to recovery");
    if device.mode == Mode::Linux {
        say("bench", "asking Orchard Linux to switch iBoot's auto-boot off and restart (as root on its serial console, or over SSH with sudo)");
        let selector = Selector { location: Some(device.location.clone()), ..Default::default() };
        match orchard_remote::recovery::restart_into_recovery(cache, &selector) {
            Ok(()) => say("ok", "Go to recovery: auto-boot is off and the system restarts; it stays off (the device stops in recovery mode at every start) until Back to iOS"),
            Err(e) => say("failed", &format!("Go to recovery: {}", text(&e))),
        }
        return;
    }
    let Some(udid) = device.identity.udid.as_deref().filter(|_| device.mode == Mode::Normal) else {
        say("failed", &format!("Go to recovery: needs the device in iOS or Orchard Linux; it is in {}", mode_label(device)));
        return;
    };
    match crate::lockdown::enter_recovery(Path::new(crate::usbmux::SOCKET), udid) {
        Ok(()) => say("ok", "Go to recovery: iOS took the request; the device restarts"),
        Err(e) => say("failed", &format!("Go to recovery: {}", text(&e))),
    }
}

/// Recovery mode back to iOS: auto-boot on, then restart.
pub fn back_to_ios(device: &Device) {
    say("you", "> Back to iOS");
    if device.mode != Mode::Recovery {
        say("failed", &format!("Back to iOS: needs recovery mode; the device is in {}", mode_label(device)));
        return;
    }
    let wait = Duration::from_secs(10);
    let result = orchard_usb::recovery::Recovery::open(device).and_then(|mut recovery| {
        crate::recovery_mode::set_auto_boot(|command| recovery.command(command, wait), true)?;
        recovery.command("reboot", wait)
    });
    match result {
        Ok(_) => say("ok", "Back to iOS: auto-boot set, restart sent"),
        Err(e) => say("failed", &format!("Back to iOS: {e}{}", denied(&e))),
    }
}

/// Installs Orchard's USB rule (Linux), which asks for admin rights once.
pub fn install_usb_rule() {
    say("you", "> Install Orchard's USB rule (admin)");
    match crate::usb_access::request() {
        Ok(()) => say("ok", "Orchard's USB rule is installed; it applies to devices that connect from now on"),
        Err(e) => say("failed", &format!("Install Orchard's USB rule: {}", text(&e))),
    }
}

fn first_line(command: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(command).args(args).output().ok()?;
    String::from_utf8_lossy(&output.stdout).lines().next().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty())
}

fn value_of(file: &str, key: &str, separator: char) -> Option<String> {
    std::fs::read_to_string(file).ok()?.lines().find_map(|line| {
        let (name, value) = line.split_once(separator)?;
        (name.trim() == key).then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// The computer, for the head of the log: what a report needs and people
/// leave out.
pub fn computer() -> Vec<String> {
    let unknown = || "not read".to_owned();
    let (cpu, system) = if cfg!(target_os = "linux") {
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|k| k.trim().to_owned()).unwrap_or_else(|_| unknown());
        (value_of("/proc/cpuinfo", "model name", ':'), format!("{} · kernel {kernel}", value_of("/etc/os-release", "PRETTY_NAME", '=').unwrap_or_else(unknown)))
    } else if cfg!(target_os = "macos") {
        (first_line("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]), format!("macOS {}", first_line("/usr/bin/sw_vers", &["-productVersion"]).unwrap_or_else(unknown)))
    } else {
        (None, std::env::consts::OS.to_owned())
    };
    vec![
        format!("Orchard {}", orchard_version::with_commit()),
        format!("CPU: {} ({})", cpu.unwrap_or_else(unknown), std::env::consts::ARCH),
        format!("System: {system}"),
    ]
}

/// The way to the device at macOS `location` ("0x1100000") in `ioreg -p
/// IOUSB` output: each entry's depth is where its "+-o" sits, its location
/// the hex after "@"; the device's parents are the controller and hubs.
fn usb_path_macos(tree: &str, location: &str) -> Vec<String> {
    let wanted = location.strip_prefix("0x").and_then(|l| u64::from_str_radix(l, 16).ok());
    let entries: Vec<(usize, String, Option<u64>, String)> = tree
        .lines()
        .filter_map(|line| {
            let depth = line.find("+-o ")?;
            let rest = &line[depth + 4..];
            let (name, class) = rest.split_once("  <class ").unwrap_or((rest, ""));
            let (shown, at) = name.rsplit_once('@').map_or((name, None), |(n, a)| (n, u64::from_str_radix(a.trim(), 16).ok()));
            Some((depth, shown.trim().to_owned(), at, class.split(',').next().unwrap_or("").to_owned()))
        })
        .collect();
    let Some(index) = wanted.and_then(|w| entries.iter().position(|e| e.2 == Some(w))) else {
        return vec![format!("USB location: {location} (not in the USB registry now)")];
    };
    let mut parents = Vec::new();
    let mut depth = entries[index].0;
    for entry in entries[..index].iter().rev() {
        if entry.0 < depth {
            depth = entry.0;
            parents.push(entry);
        }
    }
    parents.reverse();
    let mut lines = Vec::new();
    // The first parent under Root is the controller; the rest are hubs.
    for (n, (_, name, at, class)) in parents.iter().filter(|e| e.1 != "Root").enumerate() {
        let at = at.map_or_else(String::new, |a| format!(" at 0x{a:x}"));
        lines.push(match n {
            0 => format!("USB controller: {name} ({class}){at}"),
            _ => format!("Hub{at}: {name}"),
        });
    }
    let direct = parents.iter().filter(|e| e.1 != "Root").count() <= 1;
    lines.push(format!("Port: {location}{}", if direct { " (on the computer itself, no hub)" } else { "" }));
    lines
}

/// The device a start works on into the run log and the log's name
/// (`orchard_cache::runlog::device`): its board, mode and USB port.
pub fn say_device(board: &str, usb: &orchard_usb::Device) {
    runlog::device(board, &format!("{board}, {:?} at {}", usb.mode, usb.location));
}

/// [`usb_path`] into the run log, once for each location in a process: where
/// a start first knows which port its device is on.
pub fn say_usb_path(location: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().expect("paths lock");
    if said.iter().any(|l| l == location) {
        return;
    }
    said.push(location.to_owned());
    for line in usb_path(location) {
        say("setup", &line);
    }
}

/// The way from the computer to the device at `location`: the controller
/// and every hub between, with what they say they are (Linux: sysfs; macOS:
/// the registry's USB plane).
pub fn usb_path(location: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if cfg!(target_os = "macos") {
        let tree = std::process::Command::new("/usr/sbin/ioreg").args(["-p", "IOUSB", "-w0"]).output();
        return match tree {
            Ok(out) if out.status.success() => usb_path_macos(&String::from_utf8_lossy(&out.stdout), location),
            Ok(out) => vec![format!("USB location: {location} (ioreg failed: {})", String::from_utf8_lossy(&out.stderr).trim())],
            Err(e) => vec![format!("USB location: {location} (ioreg could not start: {e})")],
        };
    }
    if !cfg!(target_os = "linux") || location.is_empty() || location.starts_with("0x") || location.contains('/') {
        lines.push(format!("USB location: {location} (controller and hubs not read on this system)"));
        return lines;
    }
    let sysfs = Path::new(SYSFS);
    let read = |dir: &Path, name: &str| std::fs::read_to_string(dir.join(name)).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let named = |dir: &Path| {
        let ids = format!("{}:{}", read(dir, "idVendor").unwrap_or_default(), read(dir, "idProduct").unwrap_or_default());
        let name = [read(dir, "manufacturer"), read(dir, "product")].into_iter().flatten().collect::<Vec<_>>().join(" ");
        format!("{name} [{ids}] · USB {} · {} Mbit/s", read(dir, "version").unwrap_or_default(), read(dir, "speed").unwrap_or_default())
    };
    let Some((bus, ports)) = location.split_once('-') else { return lines };
    let root = sysfs.join(format!("usb{bus}"));
    let controller = std::fs::canonicalize(&root).ok().and_then(|p| p.parent().map(Path::to_owned));
    let driver = controller.as_deref().and_then(|c| std::fs::read_link(c.join("driver")).ok()).and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()));
    lines.push(format!("USB controller: {} · {}", driver.unwrap_or_else(|| "not read".to_owned()), named(&root)));
    let chain: Vec<&str> = ports.split('.').collect();
    for depth in 1..chain.len() {
        let hub = format!("{bus}-{}", chain[..depth].join("."));
        lines.push(format!("Hub at {hub}: {}", named(&sysfs.join(&hub))));
    }
    lines.push(format!("Port: {location}{}", if chain.len() == 1 { " (on the computer itself, no hub)" } else { "" }));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usb_path_on_macos_names_the_controller_and_hubs() {
        let tree = "+-o Root  <class IORegistryEntry, id 0x1>\n  +-o AppleT8132USBXHCI@01000000  <class AppleT8132USBXHCI, id 0x2>\n  +-o AppleT8132USBXHCI@00000000  <class AppleT8132USBXHCI, id 0x3>\n  | +-o USB2.0 Hub@00100000  <class IOUSBHostDevice, id 0x4>\n  | | +-o iPad@00140000  <class IOUSBHostDevice, id 0x5>\n  | +-o Omarchy@00200000  <class IOUSBHostDevice, id 0x6>\n";
        assert_eq!(usb_path_macos(tree, "0x140000"), vec!["USB controller: AppleT8132USBXHCI (AppleT8132USBXHCI) at 0x0", "Hub at 0x100000: USB2.0 Hub", "Port: 0x140000"]);
        assert_eq!(usb_path_macos(tree, "0x200000"), vec!["USB controller: AppleT8132USBXHCI (AppleT8132USBXHCI) at 0x0", "Port: 0x200000 (on the computer itself, no hub)"]);
        assert_eq!(usb_path_macos(tree, "0x300000"), vec!["USB location: 0x300000 (not in the USB registry now)"]);
    }
    use orchard_usb::Identity;

    fn device(mode: Mode, pwned: Option<&str>) -> Device {
        Device { mode, system: None, location: "4-1".to_owned(), address: 7, product: None, identity: Identity { pwned: pwned.map(str::to_owned), chip: Some("8010".to_owned()), board_id: Some("0c".to_owned()), ..Identity::default() }, approval_pending: false }
    }

    fn bench() -> Bench {
        let (events, _) = channel();
        Bench::start(crate::exec::Executor::new(None, Path::new("/nonexistent"), events))
    }

    fn ready(bench: &Bench, device: Option<&Device>, step: Step) -> Ready {
        bench.steps(device, Chain::Gaster).into_iter().find(|(s, _)| *s == step).expect("the step is listed").1
    }

    #[test]
    fn the_mode_names_the_boot_roms_mark() {
        assert_eq!(mode_label(&device(Mode::Dfu, None)), "DFU, pwned: --");
        assert_eq!(mode_label(&device(Mode::Dfu, Some("gaster"))), "DFU, pwned: gaster");
        assert_eq!(mode_label(&device(Mode::Recovery, None)), "recovery");
    }

    #[test]
    fn only_the_step_the_device_is_ready_for_can_be_pressed() {
        let bench = bench();
        // Nothing connected: nothing to press.
        assert!(bench.steps(None, Chain::Gaster).iter().all(|(_, r)| matches!(r, Ready::Needs(_))));
        // Plain DFU: the files first, which need no exploit; then the exploit, and nothing after it.
        let plain = device(Mode::Dfu, None);
        assert_eq!(ready(&bench, Some(&plain), Step::Prepare), Ready::Now);
        assert_eq!(ready(&bench, Some(&plain), Step::Exploit), Ready::Needs("needs the files prepared"));
        bench.shared.done.lock().unwrap().push((Step::Prepare, 2.5));
        // The keys have to come from the device: there is a step for that.
        *bench.shared.needs_keys.lock().unwrap() = Some(true);
        assert_eq!(ready(&bench, Some(&plain), Step::Exploit), Ready::Now);
        assert_eq!(ready(&bench, Some(&plain), Step::Keys), Ready::Needs("needs DFU, pwned: gaster"));
        assert_eq!(ready(&bench, Some(&plain), Step::Clear), Ready::Needs("needs keys"));
        // Entered by gaster: the keys, and not the exploit again.
        let entered = device(Mode::Dfu, Some("gaster"));
        assert_eq!(ready(&bench, Some(&entered), Step::Exploit), Ready::Needs("already pwned: gaster"));
        assert_eq!(ready(&bench, Some(&entered), Step::Keys), Ready::Now);
        // Another tool's mark: neither.
        let other = device(Mode::Dfu, Some("checkm8"));
        assert_eq!(ready(&bench, Some(&other), Step::Exploit), Ready::Needs("needs DFU, pwned: --"));
        // Recovery mode alone does not open the later steps: what comes before them was not sent.
        let recovery = device(Mode::Recovery, None);
        assert_eq!(ready(&bench, Some(&recovery), Step::DeviceTree), Ready::Needs("needs patched iBoot in recovery"));
        assert_eq!(ready(&bench, Some(&recovery), Step::Start), Ready::Needs("needs m1n1 sent"));
    }

    #[test]
    fn a_done_step_opens_the_next_one() {
        let bench = bench();
        let entered = device(Mode::Dfu, Some("gaster"));
        // Keys on this computer: no such step, and the built iBoot opens the clear.
        bench.shared.done.lock().unwrap().push((Step::Prepare, 2.5));
        *bench.shared.needs_keys.lock().unwrap() = Some(false);
        assert!(bench.steps(Some(&entered), Chain::Gaster).iter().all(|(s, _)| *s != Step::Keys));
        assert_eq!(ready(&bench, Some(&entered), Step::Clear), Ready::Needs("needs the files prepared"));
        bench.shared.built.store(true, Ordering::SeqCst);
        assert_eq!(ready(&bench, Some(&entered), Step::Clear), Ready::Now);
        assert_eq!(ready(&bench, Some(&entered), Step::Ibss), Ready::Needs("needs a cleared DFU state"));
        // A chip that loads no iBEC has no such step.
        *bench.shared.two_stage.lock().unwrap() = Some(false);
        assert!(bench.steps(Some(&entered), Chain::Gaster).iter().all(|(s, _)| *s != Step::Ibec));
    }

    #[test]
    fn a_programs_output_is_its_messages() {
        let checkra1n = "#\n# Checkra1n 0.1337.3\n#\n | - [12/13/26 16:38:04] <Info> src/stage1/checkrain.c:290:PerformCheckm8(): \n | ----> Checkmate!\n -\n | - [12/13/26 16:38:12] <Info> src/stage1/checkrain.c:407:FoundDevice(): \n | ----> Booting PongoOS...\n -\n";
        assert_eq!(said_by_program(checkra1n), "Checkmate!\nBooting PongoOS...\n");
        let palera1n = " \x1b[38;5;47m[2026/11/25 03:56:42]\x1b[0m  \x1b[1m<Log>\x1b[0m Found DFU mode device\n:: Made by: asdfugil\n - [11/25/26 05:07:45] <Error>: Unable to perform checkm8: ffffffff\n";
        assert_eq!(said_by_program(palera1n), "Found DFU mode device\nError: Unable to perform checkm8: ffffffff\n");
    }

    #[test]
    fn the_pongo_chain_runs_its_program_again_from_dfu() {
        let bench = bench();
        let chain = Chain::Pongo(Program::Checkra1n1337);
        let run = Step::Run(Program::Checkra1n1337);
        let ready = |device: &Device, step: Step| bench.steps(Some(device), chain).into_iter().find(|(s, _)| *s == step).expect("the step is listed").1;
        assert_eq!(bench.steps(None, chain).len(), 3);
        // DFU mode, whatever the mark: the program can be run, also a second time.
        assert_eq!(ready(&device(Mode::Dfu, None), run), Ready::Now);
        bench.shared.done.lock().unwrap().push((run, 20.0));
        assert_eq!(ready(&device(Mode::Dfu, Some("checkra1n")), run), Ready::Now);
        // Pongo on USB: the program is done, m1n1 can be sent, and started only after that.
        let pongo = device(Mode::Pongo, None);
        assert_eq!(ready(&pongo, run), Ready::Done(20.0));
        assert_eq!(ready(&pongo, Step::PongoSend), Ready::Now);
        assert_eq!(ready(&pongo, Step::PongoStart), Ready::Needs("needs m1n1 sent"));
        assert_eq!(ready(&device(Mode::Dfu, None), Step::PongoSend), Ready::Needs("needs Pongo on USB"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_port_is_found_without_a_device_on_it() {
        assert_eq!(port_switch("4-1"), Some(Path::new(SYSFS).join("4-0:1.0/usb4-port1/disable")));
        assert_eq!(port_switch("3-1.2"), Some(Path::new(SYSFS).join("3-1:1.0/3-1-port2/disable")));
        assert_eq!(port_switch("0x2100000"), None);
    }
}

#[cfg(test)]
mod dry_run {
    use super::*;

    /// By hand, never in CI: makes the chain's files for BOARD as a first
    /// step would, without a device. Downloads.
    #[test]
    #[ignore = "downloads the board's firmware; run by hand"]
    fn the_files_are_made_for_a_board() {
        let (events, kept) = channel();
        std::thread::spawn(move || for _ in kept {});
        let executor = crate::driver::Options::new(orchard_flow::App::Installer).executor(events).map_err(|e| text(&e)).unwrap();
        let catalog = Catalog::open(&executor.data().map_err(|e| text(&e)).unwrap()).map_err(|e| text(&e)).unwrap();
        let name = std::env::var("BOARD").unwrap_or_else(|_| "j71b".to_owned());
        let board = catalog.board(&name).map_err(|e| text(&e)).unwrap();
        let device = Device { mode: Mode::Dfu, system: None, location: "0x1".to_owned(), address: 1, product: None, identity: orchard_usb::Identity { chip: Some(format!("{:x}", board.chip)), board_id: Some(format!("{:x}", board.board)), ..Default::default() }, approval_pending: false };
        let shared = Shared { running: AtomicBool::new(false), busy_cpu: AtomicBool::new(false), stop: AtomicBool::new(false), done: Mutex::new(Vec::new()), two_stage: Mutex::new(None), needs_keys: Mutex::new(None), built: AtomicBool::new(false), timing: Mutex::new(orchard_timing()), current: Mutex::new(None), load: Mutex::new(None), board: Mutex::new(None) };
        let mut slot = None;
        let started = Instant::now();
        let made = files(&executor, &shared, &mut slot, &device).map(|f| (f.m1n1.len(), f.stub.len(), f.prepared.as_ref().is_some_and(|p| p.needs_device()))).map_err(|e| text(&e));
        println!("{name}: {made:?} (m1n1 bytes, stub bytes, keys need the device) in {:.1} s; two-stage: {:?}", started.elapsed().as_secs_f64(), shared.two_stage.lock().unwrap());
        let worker = slot.as_mut().map(|f| worker(&executor, f).map(|w| w.bytes.len()).map_err(|e| text(&e)));
        println!("worker: {worker:?}");
        for program in Program::ALL {
            let fetched = program.pin().ok_or_else(|| "no build for this computer".to_owned()).and_then(|(pin, release)| executor.palera1n(pin, release).map_err(|e| text(&e))).map(|path| path.is_file());
            println!("{}: {fetched:?} · args {:?}", program.label(), program.args(Path::new("/cache/pongo.bin")));
        }
        for device in orchard_usb::list().unwrap_or_default() {
            println!("open on {} ({}): {:?}", device.location, mode_label(&device), programs(&device.location));
        }
        println!("pongo image: {:?}", executor.pongo_image().map(|p| p.is_file()).map_err(|e| text(&e)));
        println!("m1n1 for Pongo: {:?}", executor.orchard_tools().and_then(|t| executor.download(&t.m1n1)).map(|p| p.is_file()).map_err(|e| text(&e)));
    }
}
