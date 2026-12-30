//! Boots the install system from DFU: `palera1n -p -k pongo.bin`, then the
//! install payload to Pongo and `bootm` (orchard's `boot_payload`). The
//! install system then shows up on USB by itself, and the watcher opens it.
//!
//! Continuity: a session follows the device from DFU mode on, at the port
//! it is on, and refuses another device there; plugged into another port,
//! the device is followed there only when its own port is empty and it is
//! the one Apple device in that mode. The install system's receiver checks
//! the ECID again when it is opened.
use crate::exec::Executor;
use orchard_boards::install_env;
use orchard_cache::{Code, Error, Result};
use orchard_flow::Device;
use orchard_device::select::Selector;
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_usb::{Host, Mode};
use std::time::{Duration, Instant};

const PALERA1N_SECONDS: u64 = 120;
/// How long the exploit is tried again while the device stays in DFU mode.
/// On some computers it takes many attempts (seen up to 20 minutes).
const START_WINDOW: Duration = Duration::from_secs(20 * 60);
/// After a failed attempt: how long to look where the device went.
const SETTLE_SECONDS: u64 = 15;
/// How long Pongo may take to show up on USB once palera1n has ended (seen
/// 40–42 s on an iPad Air with a Raspberry Pi 4 host, orchard#239).
const PONGO_SECONDS: u64 = 60;
/// A full boot uploads the patchfinder, ramdisk and overlay before iPadOS starts.
const IPADOS_SECONDS: u64 = 240;

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::NotFound, message.into())
}

/// What the chain says when another Apple device is on USB: it stops rather
/// than let palera1n or a wait take the wrong one.
pub const ANOTHER: &str = "another device is connected";

/// A session on the flow's device, which is in DFU mode: it follows the
/// device through its modes at the port it is on, and continues the lock
/// the window holds.
pub(crate) fn session(device: &Device) -> Result<Session<Host>> {
    // MediaTek's download mode has no ECID: the device is known by its port.
    if let Some(session) = crate::mediatek::session_for(&device.id.0)? {
        return Ok(session);
    }
    // Nor has a phone in lk2nd's fastboot.
    if let Some(session) = crate::lk2nd::session_for(&device.id.0)? {
        return Ok(session);
    }
    let selector = Selector { ecid: Some(device.id.0.clone()), location: None, mode: None, ..Default::default() };
    Session::start(Host, &selector, None)
}

/// Fails when another Apple device is on USB, in any mode: palera1n and
/// checkra1n take the first device they find.
fn alone(session: &Session<Host>) -> Result<()> {
    let listed = orchard_usb::list().map_err(|e| fail(e.to_string()))?;
    let target = orchard_usb::Target { ecid: session.identity().ecid.as_deref(), location: Some(&session.device().location) };
    match orchard_usb::others(&listed, Some(target)).is_empty() {
        true => Ok(()),
        false => Err(fail(ANOTHER)),
    }
}

/// Whether the session's device is in `mode` right now.
fn now_in(session: &mut Session<Host>, mode: Mode) -> Result<bool> {
    if let Err(another) = alone(session) {
        // The device itself, plugged into another port (one without an
        // ECID passes for another device there): the session follows it
        // only when nothing else can be meant, and then nothing else may
        // be on USB either.
        return match session.wait_for(mode, Duration::from_millis(1)) {
            Ok(_) => alone(session).map(|()| true),
            Err(_) => Err(another),
        };
    }
    match session.wait_for(mode, Duration::from_millis(1)) {
        Ok(_) => Ok(true),
        Err(e) if e.code == Code::Timeout => Ok(false),
        Err(e) => Err(e),
    }
}

/// The install payload for this device: m1n1, the layer's kernel, initrd and
/// device tree, and the install tools with the device's ECID.
pub fn payload(executor: &Executor, device: &Device) -> Result<Vec<u8>> {
    let m1n1 = match given_m1n1(executor, false)? {
        Some(m1n1) => m1n1,
        None => std::fs::read(executor.download(&executor.orchard_tools()?.m1n1)?)?,
    };
    payload_behind(executor, device, &m1n1)
}

/// The m1n1 given for this run (`--m1n1 FILE`), if one was, checked to be the
/// build the route takes: a patched iBoot starts the Mach-O build, Pongo the
/// plain one.
fn given_m1n1(executor: &Executor, ibss: bool) -> Result<Option<Vec<u8>>> {
    let Some(m1n1) = executor.given_m1n1()? else { return Ok(None) };
    let macho = orchard_formats::m1n1::is_macho(&m1n1) || orchard_formats::m1n1::is_macho_arm(&m1n1);
    match (ibss, macho) {
        (true, false) => Err(Error::new(Code::InvalidInput, "the ibss route takes m1n1's Mach-O build (m1n1-idevice.macho)")),
        (false, true) => Err(Error::new(Code::InvalidInput, "this route takes m1n1's plain build (m1n1.bin)")),
        _ => Ok(Some(m1n1)),
    }
}

/// A 32-bit board's Mach-O from the distribution release. There is no
/// generic fallback here: N42's early setup is board-specific.
pub(crate) fn release_m1n1_armv7(executor: &Executor, board: &str) -> Result<Option<Vec<u8>>> {
    let release = executor.release_for(board)?;
    let Some(receipt) = release.m1n1_armv7_for(board) else { return Ok(None) };
    Ok(Some(std::fs::read(executor.download(receipt)?)?))
}

/// The install payload behind `m1n1`: its plain build for Pongo, its Mach-O
/// build for a patched iBoot.
fn payload_behind(executor: &Executor, device: &Device, m1n1: &[u8]) -> Result<Vec<u8>> {
    let (boot, add_on) = install_files(executor, device)?;
    let rel = executor.release_for(&device.board)?;
    let logo = rel.logo.as_ref().map(|l| executor.download(l).and_then(|p| Ok(std::fs::read(p)?))).transpose()?;
    install_env::payload(m1n1, logo.as_deref(), &boot, &add_on)
}

/// The install system's files for this device: the layer's kernel, initrd
/// and device tree, and the add-on with the install tools and its ECID.
fn install_files(executor: &Executor, device: &Device) -> Result<(install_env::BootFiles, Vec<u8>)> {
    let rel = executor.release_for(&device.board)?;
    let layer = &rel
        .platform_for(&device.board)
        .ok_or_else(|| fail(format!("{} does not cover {} yet", rel.name, device.board)))?
        .layer;
    let layer = std::fs::read(executor.download(layer)?)?;
    let tree = executor.devicetree(&device.board)?;
    let boot = install_env::boot_files(&layer, &format!("{tree}.dtb"))?;
    let ecid = u64::from_str_radix(&device.id.0, 16).map_err(|_| fail("the device's ECID is not hex"))?;
    executor.check_install_tools(&device.board)?;
    let tools = std::fs::read(executor.download(rel.install_tools()?)?)?;
    let add_on = install_env::add_on(&tools, &install_env::Device { ecid, disk_file: executor.disk_file().is_some(), whole_emmc: crate::mediatek_emmc::add_on_keys(executor, device)? })?;
    Ok((boot, add_on))
}

/// The install system through the proxy of the m1n1 the device waits in
/// (`orchard install` finding it there): no boot route and no DFU round.
/// Only the proxy's stable calls are used, so whichever m1n1 runs will do;
/// it keeps its own screen (the release's logo goes with a payload only).
fn install_env_from_proxy(executor: &Executor, session: &mut Session<Host>, device: &Device) -> Result<()> {
    let (boot, add_on) = install_files(executor, device)?;
    let (initramfs, bootargs) = install_env::install_parts(&boot, &add_on);
    let compressed = boot.kernel.starts_with(&[0x1f, 0x8b]);
    let deadline = orchard_device::deadline::Deadline::after(Duration::from_secs(300));
    let say = |step: &str| orchard_cache::note!("{} install from m1n1: {step}", crate::install::stamp());
    let _handoff = crate::handoff::begin();
    crate::proxy_linux::start(session, &deadline, &say, &boot.kernel, compressed, &boot.tree, &initramfs, Some(&bootargs))
}

/// Runs palera1n on the device in DFU: checks it is the user's device
/// first, resets its USB port on Linux if it doesn't come back after
/// checkm8, and logs palera1n's output in the cache.
fn run_palera1n(executor: &Executor, session: &mut Session<Host>, args: &[std::ffi::OsString], seconds: u64) -> Result<std::path::PathBuf> {
    run_palera1n_from(executor, session, Mode::Dfu, args, seconds)
}

/// palera1n on the device in `from`: DFU (the exploit, with the port reset
/// on Linux), or Pongo (palera1n carries on from there).
fn run_palera1n_from(executor: &Executor, session: &mut Session<Host>, from: Mode, args: &[std::ffi::OsString], seconds: u64) -> Result<std::path::PathBuf> {
    let (pin, release) = crate::flags::palera1n_pin().ok_or_else(|| fail("palera1n publishes no build for this computer"))?;
    let palera1n = executor.palera1n(pin, release)?;
    run_tool(executor, session, from, "palera1n", &labelled("palera1n", release), &palera1n, args, seconds)
}

/// checkra1n's exploit and Pongo with `pongo_image`,
/// with the arguments orchard's Python CLI runs it with.
fn run_checkra1n(executor: &Executor, session: &mut Session<Host>, pongo_image: &std::path::Path, seconds: u64) -> Result<std::path::PathBuf> {
    let (pin, release) = crate::flags::checkra1n_pin().ok_or_else(|| fail("checkra1n publishes no build for this computer"))?;
    let checkra1n = executor.palera1n(pin, release)?;
    let args: Vec<std::ffi::OsString> = ["-E", "-p", "-v", "-n", "-k"].iter().map(Into::into).chain([pongo_image.as_os_str().to_owned()]).collect();
    run_tool(executor, session, Mode::Dfu, "checkra1n", &labelled("checkra1n", release), &checkra1n, &args, seconds)
}

/// The tool with its version, from the release it is pinned to: "palera1n 2.4".
fn labelled(name: &str, release: &str) -> String {
    let version = release.trim_end_matches('/').rsplit('/').next().unwrap_or_default().trim_start_matches('v');
    format!("{name} {version}").trim_end().to_owned()
}

/// Copies a tool's output into the run log while the tool runs, line by
/// line as it appears in the tool's own log file.
pub(crate) struct Follow {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Follow {
    pub(crate) fn start(log: std::path::PathBuf, label: String) -> Follow {
        Follow::start_with(log, label, strip_ansi)
    }

    /// With `clean` making each piece readable (and leaving out what the
    /// run log must not hold) before it is written.
    pub(crate) fn start_with(log: std::path::PathBuf, label: String, clean: fn(&str) -> String) -> Follow {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut copied = 0;
            loop {
                // Read the flag first: what the tool wrote before it was set
                // is still copied.
                let last = flag.load(Ordering::Relaxed);
                let bytes = std::fs::read(&log).unwrap_or_default();
                // Whole lines only, until the end: a line is not cut in two.
                let upto = match last {
                    true => bytes.len(),
                    false => bytes.iter().rposition(|b| *b == b'\n' || *b == b'\r').map_or(copied, |i| i + 1),
                };
                if upto > copied {
                    orchard_cache::runlog::line(&label, &clean(&String::from_utf8_lossy(&bytes[copied..upto])));
                    copied = upto;
                }
                if last {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Follow { stop, thread }
    }

    pub(crate) fn finish(self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = self.thread.join();
    }
}

/// How a followed tool ended.
#[derive(Debug)]
pub(crate) enum Ended {
    Exited(std::process::ExitStatus),
    /// Its time limit was up, and it was stopped.
    TimedOut,
    /// It waited for an answer to this question, and was stopped.
    Asked(String),
}

/// What a followed tool came to: how it ended, and all it said.
pub(crate) struct Followed {
    pub(crate) ended: Ended,
    pub(crate) lines: Vec<String>,
}

impl Followed {
    /// Its last `n` lines, one per line.
    pub(crate) fn last(&self, n: usize) -> String {
        self.lines[self.lines.len().saturating_sub(n)..].join("\n")
    }
}

/// How a tool is followed.
pub(crate) struct Watch<'a> {
    /// Its name in the run log.
    pub(crate) label: &'a str,
    /// It is stopped once this is up.
    pub(crate) limit: Duration,
    /// How long a question (a last line ending in ":" or "?") may wait
    /// unanswered before the tool is stopped; None: no question is looked for.
    pub(crate) question: Option<Duration>,
    /// Makes its output readable, and leaves out what must not be shown.
    pub(crate) clean: fn(&str) -> String,
    /// The questions it is known to ask, answered on its input.
    pub(crate) answers: &'a [Answer<'a>],
}

/// A question a tool asks, and the answer it gets.
pub(crate) struct Answer<'a> {
    /// What its unfinished last line ends with: "Continue? (yes/no):".
    pub(crate) prompt: &'a str,
    /// What one of the lines before it holds, so a prompt of the same
    /// words elsewhere is not taken for this one.
    pub(crate) after: &'a str,
    pub(crate) reply: &'a str,
    /// What Details is told when it is answered.
    pub(crate) note: &'a str,
}

/// The answer for the prompt `rest` stands at, after the finished `done`.
fn answer_for<'a>(answers: &'a [Answer<'a>], done: &[String], rest: &str) -> Option<&'a Answer<'a>> {
    answers.iter().find(|a| rest.trim_end().ends_with(a.prompt) && done.iter().rev().take(20).any(|l| l.contains(a.after)))
}

/// A line that waits for an answer: "Password:", "Trust this computer?",
/// "Continue? [y/N]".
fn is_question(line: &str) -> bool {
    let line = line.trim_end();
    let lower = line.to_ascii_lowercase();
    line.ends_with(':') || line.ends_with('?') || lower.ends_with("[y/n]") || lower.ends_with("(y/n)")
}

/// The question a tool that failed asked last, when it gave up on it: with
/// no input, xtool's own prompt reads the input's end and prints
/// "Cancelled." (in a pseudo-terminal on the prompt's line: "Trust this
/// device? Cancelled."). A question among its last lines, or one followed
/// on its line by a few words only.
fn gave_up_asking(lines: &[String]) -> Option<String> {
    for line in lines.iter().rev().take(3) {
        if line.starts_with("Error") {
            continue;
        }
        if is_question(line) {
            return Some(line.trim().to_owned());
        }
        for (at, _) in line.char_indices().rev().filter(|(_, c)| matches!(c, ':' | '?' | ']' | ')')) {
            let (asked, after) = line.split_at(at + 1);
            if is_question(asked) && after.trim().len() <= 20 && after.trim().split_whitespace().count() <= 2 {
                return Some(asked.trim().to_owned());
            }
        }
    }
    None
}

/// `text` as readable lines: the finished ones (ended by a newline or a
/// carriage return), each trimmed, and the unfinished rest.
fn split_lines(text: &str) -> (Vec<String>, String) {
    let end = text.rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let done = text[..end].split(['\n', '\r']).map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
    (done, text[end..].trim().to_owned())
}

/// Its shape without numbers: "Installing 41%" and "Installing 42%" are one.
fn shape(line: &str) -> String {
    line.chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// Runs a tool the way palera1n runs: no input, its output (stdout and
/// stderr) in `log`, copied into the run log line by line while it runs
/// ([`Follow`]), and each new line told to `say`, which shows it in the
/// window's Details. A line of a progress counter is told at most every
/// two seconds. The tool is stopped when `watch.limit` is up, or when it
/// asks a question nobody here can answer.
pub(crate) fn run_followed(command: crate::terminal::Terminal, log: (std::fs::File, std::path::PathBuf), watch: &Watch, say: &dyn Fn(&str)) -> Result<Followed> {
    let (file, path) = log;
    let follow = Follow::start_with(path.clone(), watch.label.to_owned(), watch.clean);
    // Input only for the questions it is known to ask; without, the end
    // of its input answers any question at once.
    let input = if watch.answers.is_empty() { crate::terminal::Input::None } else { crate::terminal::Input::Answers };
    let mut child = match command.spawn(file, input) {
        Ok(child) => child,
        Err(e) => {
            follow.finish();
            return Err(e.into());
        }
    };
    let read = || (watch.clean)(&String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()));
    let until = Instant::now() + watch.limit;
    let mut told = 0;
    let mut last_told: Option<(String, Instant)> = None;
    let mut tell = |line: &str| {
        let again = last_told.as_ref().is_some_and(|(said, at)| shape(said) == shape(line) && at.elapsed() < Duration::from_secs(2));
        if !again {
            say(line);
            last_told = Some((line.to_owned(), Instant::now()));
        }
    };
    // How much of the output stood when the last answer went in, and how
    // many answers went in: a question asked again and again is not
    // answered for ever.
    let (mut answered_at, mut answered) = (0usize, 0u32);
    // The last thing it said, and since when it stands there.
    let mut standing = (String::new(), Instant::now());
    let ended = loop {
        let exited = child.try_wait();
        let text = read();
        let (done, rest) = split_lines(&text);
        for line in done.iter().skip(told) {
            tell(line);
        }
        told = done.len().max(told);
        match exited {
            Ok(Some(status)) => {
                if !rest.is_empty() {
                    tell(&rest);
                }
                break Ok(Ended::Exited(status));
            }
            Ok(None) => {}
            Err(e) => break Err(e),
        }
        if Instant::now() > until {
            child.stop();
            break Ok(Ended::TimedOut);
        }
        if let Some(answer) = (!watch.answers.is_empty() && text.len() > answered_at && answered < 5).then(|| answer_for(watch.answers, &done, &rest)).flatten() {
            orchard_cache::runlog::line(watch.label, &format!("(orchard answers \"{}\" to: {rest})", answer.reply));
            tell(answer.note);
            let _ = child.answer(answer.reply);
            (answered_at, answered) = (text.len(), answered + 1);
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        if let Some(quiet) = watch.question {
            let last = if rest.is_empty() { done.last().cloned().unwrap_or_default() } else { rest };
            if last != standing.0 {
                standing = (last, Instant::now());
            } else if is_question(&last) && standing.1.elapsed() >= quiet {
                child.stop();
                break Ok(Ended::Asked(last));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(child);
    follow.finish();
    // The tool's own file, kept next to the run log, as the run log has
    // its lines: without what `watch.clean` leaves out (xtool's Apple ID)
    // and without the run's secrets.
    if let Ok(raw) = std::fs::read(&path) {
        let _ = std::fs::write(&path, orchard_cache::runlog::clean(&(watch.clean)(&String::from_utf8_lossy(&raw))));
    }
    let ended = ended?;
    let (mut lines, rest) = split_lines(&read());
    lines.extend((!rest.is_empty()).then_some(rest));
    // A failure right after a question: the question is what to say.
    let ended = match ended {
        Ended::Exited(status) if !status.success() && watch.question.is_some() => gave_up_asking(&lines).map_or(Ended::Exited(status), Ended::Asked),
        ended => ended,
    };
    Ok(Followed { ended, lines })
}

/// The Apple devices on USB right now, as the run log names them: each
/// one's mode and port. Only lists: nothing is opened.
fn usb_now() -> String {
    match orchard_usb::list() {
        Ok(devices) if devices.is_empty() => "no Apple device".to_owned(),
        Ok(devices) => devices.iter().map(|d| format!("{:?} at {}{}", d.mode, d.location, open_in(d))).collect::<Vec<_>>().join(", "),
        Err(e) => format!("not readable ({e})"),
    }
}

/// The programs that have a device open while a start can lose it to them
/// (DFU, recovery, Pongo), this one included: " [open in: NAME PID, …]".
/// Another program holding the device then shows in the log by name, as
/// does that none did. Looking sends nothing to the device.
fn open_in(device: &orchard_usb::Device) -> String {
    if !matches!(device.mode, Mode::Dfu | Mode::Recovery | Mode::Pongo) {
        return String::new();
    }
    let held: Vec<String> = orchard_usb::all_holders(&device.location).into_iter().map(|(pid, name)| format!("{name} {pid}")).collect();
    format!(" [open in: {}]", if held.is_empty() { "nothing".to_owned() } else { held.join(", ") })
}

/// Writes what USB shows into the run log whenever it changes, from a
/// thread of its own, until dropped: for a route whose steps do not look
/// at USB themselves while a tool runs.
pub(crate) struct UsbWatch {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl UsbWatch {
    pub(crate) fn start() -> UsbWatch {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut on_usb = String::new();
            loop {
                let now = usb_now();
                if now != on_usb {
                    step(&format!("USB now: {now}"));
                    on_usb = now;
                }
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        UsbWatch { stop, thread: Some(thread) }
    }
}

impl Drop for UsbWatch {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// orchard's own step, into the run log.
fn step(text: &str) {
    orchard_cache::runlog::line("orchard", text);
}

/// One run of the tool that takes the device on from `from`, its output in
/// a log of its own and followed while it runs; returns that log. A failure
/// whose log shows the tool was refused the device is a USB permission
/// timeout (usb_node.rs).
fn run_tool(executor: &Executor, session: &mut Session<Host>, from: Mode, name: &str, label: &str, palera1n: &std::path::Path, args: &[std::ffi::OsString], seconds: u64) -> Result<std::path::PathBuf> {
    if !now_in(session, from)? {
        return Err(fail(if from == Mode::Dfu { "the device is no longer in DFU mode" } else { "the device is not in Pongo" }));
    }
    let location = session.device().location.clone();
    // Linux: the device has just shown up in this mode (a replug, Pongo
    // after the exploit); the tool opens it once, and only after udev gave
    // this account access.
    crate::bench::say_usb_path(&location);
    crate::usb_node::wait_accessible(&location)?;
    crate::usb_node::old_scheme(&location);
    if let Some(ecid) = &session.identity().ecid {
        orchard_cache::runlog::hide(ecid);
    }
    // Resolved while the device is present: its sysfs node goes away after checkm8.
    let control = (from == Mode::Dfu)
        .then(|| crate::replug::port_control(&location, std::path::Path::new("/sys/bus/usb/devices")))
        .flatten();
    let (log, log_path) = executor.log_file(name)?;
    // ORCHARD_PORT_RESET_SECONDS=0: no reset.
    let reset_off = crate::flags::port_reset().is_some_and(|w| w.is_zero());
    let shown: Vec<String> = args.iter().map(|a| std::path::Path::new(a).file_name().map_or_else(|| a.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())).collect();
    step(&format!("Starting {label} {} on the device at {location} ({from:?} mode), limit {seconds} s", shown.join(" ")));
    if from == Mode::Dfu {
        step(&match (&control, reset_off) {
            (Some(_), true) => "USB port reset: switched off (ORCHARD_PORT_RESET_SECONDS=0)".to_owned(),
            (Some(_), false) => format!("USB port reset: ready, {:.1} s after the device drops if it is not back", crate::replug::timing().settle.as_secs_f64()),
            (None, _) => "USB port reset: not possible here (no writable port control for this location)".to_owned(),
        });
    }
    let follow = Follow::start(log_path.clone(), label.to_owned());
    let replug = control.filter(|_| !reset_off).map(|c| crate::replug::Watcher::start(log_path.clone(), c));
    let progress = Progress::start(log_path.clone(), label.to_owned(), executor.events());
    // An earlier run's tool still running takes the device away at once.
    for line in crate::leftovers::stop(&executor.cache().join("tools")) {
        step(&line);
    }
    // In a pseudo-terminal, so palera1n writes each line at once and its
    // progress can be followed while it runs.
    let mut command = crate::terminal::command(palera1n, args);
    // --busy-cpu: the exploit tool on a core of its own, the others busy
    // until it ends.
    let busy = (from == Mode::Dfu).then(crate::busy::plan).flatten().map(|(core, others)| {
        orchard_cache::note!("chain: busy CPU: {label} on core {core}, {} cores kept busy until it ends", others.len());
        crate::busy::pin(&mut command, core);
        crate::busy::Busy::start(&others)
    });
    // palera1n 3 runs as a command only when told to (on macOS it is an app).
    command.env("RA1N_CLI", "1");
    let child = command.spawn(log, crate::terminal::Input::None);
    let finish = |replug: Option<crate::replug::Watcher>| {
        if let Some(busy) = busy {
            busy.finish();
        }
        follow.finish();
        if let Some(resets) = replug.map(crate::replug::Watcher::finish).filter(|n| *n > 0) {
            orchard_cache::note!("chain: USB port reset {resets}x to bring the device back after checkm8");
        }
    };
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            finish(replug);
            progress.finish();
            return Err(e.into());
        }
    };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut looked = Instant::now();
    let mut on_usb = String::new();
    let status = loop {
        // What USB shows, into the run log whenever it changes.
        let now = usb_now();
        if now != on_usb {
            step(&format!("USB now: {now}"));
            on_usb = now;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() > deadline => {
                step(&format!("{label} did not end within {seconds} s: ended by orchard"));
                child.stop();
                break Err(crate::usb_node::explain(name, &location, &log_path, fail(format!("{name} did not finish"))));
            }
            // From DFU mode, iOS on USB means the device restarted normally:
            // this start can't work any more, whatever palera1n still waits for.
            Ok(None) if from == Mode::Dfu && looked.elapsed() >= Duration::from_secs(1) => {
                looked = Instant::now();
                match now_in(session, Mode::Normal) {
                    Ok(true) => {
                        step(&format!("The device runs iOS again (it restarted normally): ending {label}"));
                        child.stop();
                        break Err(restarted(&log_path));
                    }
                    // Another device: palera1n mustn't go on with two on USB
                    // (it would take one running iOS to recovery).
                    Err(e) if e.to_string().contains(ANOTHER) => {
                        step(&format!("Another Apple device is on USB: ending {label}"));
                        child.stop();
                        break Err(e);
                    }
                    _ => {}
                }
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => break Err(e.into()),
        }
    };
    finish(replug);
    progress.finish();
    match &status {
        Ok(status) => step(&format!("{label} ended ({status})")),
        Err(e) => step(&format!("{label}: {e}")),
    }
    let status = status?;
    if !status.success() {
        let failed = fail(last_error(&log_path).unwrap_or_else(|| format!("{name} failed ({status})")));
        return Err(crate::usb_node::explain(name, &location, &log_path, failed));
    }
    Ok(log_path)
}

/// palera1n's last error line, without colors and timestamp: "palera1n:
/// Unable to perform checkm8 …".
fn last_error(log: &std::path::Path) -> Option<String> {
    let text = joined(&String::from_utf8_lossy(&std::fs::read(log).ok()?));
    let line = text.lines().rev().find(|l| l.contains("<Error>"))?;
    let plain = strip_ansi(line);
    let message = plain.split("<Error>").nth(1)?.trim_start_matches(':').trim().to_owned();
    (!message.is_empty()).then(|| format!("palera1n: {message}"))
}

/// A tool's output from a pseudo-terminal as plain text: no colors, no
/// "^D" the terminal echoes for the input's end, no other control
/// characters but line ends and tabs.
pub(crate) fn plain(text: &str) -> String {
    strip_ansi(&text.replace("^D\u{8}\u{8}", "")).chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t')).collect()
}

pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

const RESTARTED: &str = "it restarted normally instead";

/// checkra1n 0.1337 writes each entry on two lines: the date, the level
/// and its source line ("| - [12/14/26 18:18:49] <Info>
/// src/stage1/checkrain.c:272:PerformCheckm8():"), then the message
/// ("| ----> Setting up the exploit"). Each such pair as one line, as
/// palera1n writes them: the date, the level and the message.
fn joined(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = strip_ansi(raw);
        if let Some(message) = line.trim().strip_prefix("| ---->") {
            if let Some(last) = out.last_mut().filter(|l| l.contains("] <")) {
                let end = last.find("] <").and_then(|at| last[at..].find('>').map(|e| at + e + 1)).unwrap_or(last.len());
                last.truncate(end);
                last.push(' ');
                last.push_str(message.trim());
                continue;
            }
        }
        out.push(line);
    }
    out.join("\n")
}

/// palera1n's log as readable lines: the time of day and the message, no
/// colors, no banner; a line repeated in a row once with "(×N)". The last
/// `keep` lines.
fn readable(text: &str, keep: usize) -> Vec<String> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for line in joined(text).lines() {
        let line = line.trim();
        let (time, rest) = match (line.find('['), line.find(']')) {
            (Some(a), Some(b)) if a < b => (line[a + 1..b].split_whitespace().last().unwrap_or("").to_owned(), line[b + 1..].trim()),
            _ => continue,
        };
        let (level, message) = match rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
            Some((level, m)) => (level, m.trim_start_matches(':').trim()),
            None => ("", rest),
        };
        if message.is_empty() {
            continue;
        }
        let message = if level.eq_ignore_ascii_case("error") { format!("Error: {message}") } else { message.to_owned() };
        match out.last_mut() {
            Some((last, n)) if last.split_once("  ").map(|(_, m)| m) == Some(message.as_str()) => *n += 1,
            _ => out.push((format!("{time}  {message}"), 1)),
        }
    }
    let notes = crate::replug::notes();
    let mut lines: Vec<String> = out.into_iter().map(|(l, n)| if n > 1 { format!("{l} (×{n})") } else { l }).collect();
    lines.extend(notes.into_iter().map(|n| format!("          {n}")));
    let skip = lines.len().saturating_sub(keep);
    lines.split_off(skip)
}

/// The device left DFU mode and started iOS normally.
fn restarted(log: &std::path::Path) -> Error {
    let why = last_error(log).map(|e| format!(" ({e})")).unwrap_or_default();
    fail(format!("{RESTARTED}{why}"))
}

/// The tool that takes a device from DFU mode to Pongo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Palera1n,
    /// The unpatched official checkra1n.
    Checkra1n,
}

/// The tool's exploit into Pongo, then Pongo on USB. A failed attempt with
/// the device still (or again) in DFU mode is tried again, up to
/// START_WINDOW, and the flow hears of each new attempt. iOS on USB ends it:
/// the device restarted, and only DFU mode by hand starts over.
fn into_pongo(executor: &Executor, session: &mut Session<Host>, pongo_image: &std::path::Path, with: Tool) -> Result<()> {
    let until = Instant::now() + START_WINDOW;
    let mut attempt = 1u32;
    // ORCHARD_KEEP_AWAKE: no deep CPU sleep for as long as the exploit runs.
    let _awake = crate::flags::stay_awake();
    loop {
        let args = [std::ffi::OsString::from("-p"), "-k".into(), pongo_image.as_os_str().to_owned()];
        let ran = match with {
            Tool::Checkra1n => run_checkra1n(executor, session, pongo_image, PALERA1N_SECONDS),
            Tool::Palera1n => run_palera1n(executor, session, &args, PALERA1N_SECONDS),
        };
        let name = if with == Tool::Checkra1n { "checkra1n" } else { "palera1n" };
        let failed = match ran {
            Ok(log) => {
                let ended = Instant::now();
                let mut deadline = ended + Duration::from_secs(PONGO_SECONDS);
                let mut stalled = false;
                let mut told = |lost: bool| {
                    if lost != stalled {
                        stalled = lost;
                        let _ = executor.events().send(if lost { orchard_flow::Event::BootStalled } else { orchard_flow::Event::BootResumed });
                    }
                };
                loop {
                    if now_in(session, Mode::Pongo)? {
                        told(false);
                        return Ok(());
                    }
                    // Not back by itself: the person replugs it, and has the
                    // time to.
                    if ended.elapsed() >= STALLED && deadline < ended + REPLUG_WAIT {
                        told(true);
                        deadline = ended + REPLUG_WAIT;
                    }
                    if now_in(session, Mode::Normal)? {
                        told(false);
                        return Err(fail(format!("{RESTARTED} of starting Pongo")));
                    }
                    if Instant::now() > deadline {
                        told(false);
                        // The tool said it started Pongo: one refused open
                        // on the way is what went wrong.
                        break crate::usb_node::explain(name, &session.device().location.clone(), &log, fail("Pongo did not appear on USB"));
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            Err(e) => e,
        };
        let why = failed.to_string();
        if why.contains(RESTARTED) || why.contains(ANOTHER) || Instant::now() > until {
            return Err(failed);
        }
        // Where did it go? Still or again in DFU mode: once more.
        let look = Instant::now() + Duration::from_secs(SETTLE_SECONDS);
        let again = loop {
            // Pongo after all, later than PONGO_SECONDS: carry on with it.
            if now_in(session, Mode::Pongo)? {
                return Ok(());
            }
            if now_in(session, Mode::Dfu)? {
                break true;
            }
            if now_in(session, Mode::Normal)? || Instant::now() > look {
                break false;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        if !again {
            let normal = now_in(session, Mode::Normal)?;
            return Err(if normal { fail(format!("{RESTARTED} ({failed})")) } else { failed });
        }
        attempt += 1;
        orchard_cache::note!("chain: exploit attempt {attempt} ({failed})");
        let _ = executor.events().send(orchard_flow::Event::StartAttempt(attempt));
    }
}

/// How long a start goes without the device after checkm8, counted over the
/// tool's attempts, before "Reconnect the cable" comes up, on every host and
/// while Linux's port resets still run (a device that comes back by itself
/// takes 7 to 8 s; a host that never brings it back needs the replug,
/// orchard#686).
pub(crate) const STALLED: Duration = Duration::from_secs(15);
/// How long Pongo is waited for once the person was asked to replug.
pub(crate) const REPLUG_WAIT: Duration = Duration::from_secs(180);
/// A stall this old belongs to an earlier start.
const STALL_FORGOTTEN: Duration = Duration::from_secs(180);
static STALLED_SINCE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Follows palera1n's log while it runs and tells the flow: the stall after
/// checkm8 (the device must be replugged at the device), its end, and the
/// start of iPadOS's boot.
struct Progress {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Progress {
    /// Follows palera1n's log: the replug dialog each time the device doesn't
    /// come back, after checkm8 and after Pongo was sent (the same reading as
    /// the Linux port reset; the dialog does not wait for the resets to give
    /// up), and "Booting".
    fn start(log: std::path::PathBuf, tool: String, events: std::sync::mpsc::Sender<orchard_flow::Event>) -> Progress {
        use crate::replug::{Away, Drops};
        use orchard_flow::Event;
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        crate::replug::clear_notes();
        let thread = std::thread::spawn(move || {
            let (mut stalled, mut booting) = (false, false);
            // Each drop on its own: after checkm8, and once Pongo was sent.
            let mut drops = Drops::default();
            let mut shown: Vec<String> = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                // The Details panel's lines, when they changed.
                if let Ok(text) = std::fs::read(&log) {
                    let lines = readable(&String::from_utf8_lossy(&text), 60);
                    if lines != shown {
                        shown = lines.clone();
                        let _ = events.send(Event::StartLog(tool.clone(), lines));
                    }
                }
                let away = drops.read(&log, crate::replug::timing());
                let back = away == Away::Back;
                // How long the start has been without the device, over the
                // tool's attempts: the notice comes only after STALLED.
                let long = {
                    let mut since = STALLED_SINCE.lock().expect("stall clock");
                    if back || since.is_some_and(|at| at.elapsed() > STALL_FORGOTTEN) {
                        *since = None;
                    } else if since.is_none() && away == Away::Yes {
                        *since = Some(Instant::now());
                    }
                    since.is_some_and(|at| at.elapsed() >= STALLED)
                };
                if !stalled && !back && long {
                    stalled = true;
                    let _ = events.send(Event::BootStalled);
                }
                if stalled && back {
                    stalled = false;
                    let _ = events.send(Event::BootResumed);
                }
                if !booting && std::fs::read(&log).is_ok_and(|t| String::from_utf8_lossy(&t).contains("Booting...")) {
                    booting = true;
                    let _ = events.send(Event::BootBooting);
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            if stalled {
                let _ = events.send(Event::BootResumed);
            }
        });
        Progress { stop, thread }
    }

    fn finish(self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = self.thread.join();
    }
}

/// iPadOS with the companion's overlay, in two palera1n runs: the exploit
/// and Pongo (`-p`), then `-l -o overlay.dmg` from Pongo. In one run A9
/// devices stop in Pongo (a known palera1n quirk); from Pongo it goes on.
/// palera1n boots iPadOS by itself; the companion then shows up through
/// iPadOS's USB (normal mode).
pub fn boot_ipados(executor: &Executor, device: &Device) -> Result<()> {
    let overlay = executor.overlay()?;
    let mut session = session(device)?;
    boot_ipados_with(executor, &mut session, &overlay)
}

/// iPadOS with `overlay`, the palera1n access route: what the overlay
/// carries (an app and its root helper) then runs inside iPadOS.
pub fn boot_ipados_with(executor: &Executor, session: &mut Session<Host>, overlay: &std::path::Path) -> Result<()> {
    // Orchard's Pongo (or `--pongo`'s), as every other boot.
    let ours = executor.pongo_image()?;
    // From the exploit until palera1n has handed iPadOS its boot.
    let _handoff = crate::handoff::begin();
    // palera1n goes on from its own Pongo start.
    into_pongo(executor, session, &ours, Tool::Palera1n)?;
    let second = vec![std::ffi::OsString::from("-l"), "-o".into(), overlay.as_os_str().to_owned(), "-k".into(), ours.into_os_string()];
    run_palera1n_from(executor, session, Mode::Pongo, &second, IPADOS_SECONDS).map(|_| ())
}

/// The launcher's loader, by the boot route: palera1n or checkra1n → Pongo →
/// the release's m1n1 → `bootm`, or the `ibss` route; then m1n1's proxy on USB.
/// m1n1 reads the device's boot partition itself; nothing else comes from
/// the host (orchard's `orchard launch`).
pub fn start_m1n1(executor: &Executor, device: &Device) -> Result<orchard_usb::Device> {
    let mut session = session(device)?;
    send_m1n1(executor, &mut session, device, false)?;
    match session.wait_for(Mode::M1n1, Duration::from_secs(30)) {
        Ok(usb) => Ok(usb.clone()),
        Err(e) if e.code == Code::Timeout => Err(fail("m1n1 did not appear on USB")),
        Err(e) => Err(e),
    }
}

/// How long an m1n1 told to start the system by itself may take to show up
/// on USB, which it does only where it can't, or where its picker waits.
const BY_ITSELF: Duration = Duration::from_secs(12);

/// [`start_m1n1`], with m1n1 told to start the installed system by itself:
/// it needs no computer from here on. None once it is on its way; the
/// device in m1n1's proxy where m1n1 waits there instead (its boot picker is
/// open, nothing is installed, or it is a build that doesn't do this).
pub fn start_by_itself(executor: &Executor, device: &Device) -> Result<Option<orchard_usb::Device>> {
    let mut session = session(device)?;
    send_m1n1(executor, &mut session, device, true)?;
    match session.wait_for(Mode::M1n1, BY_ITSELF) {
        Ok(usb) => Ok(Some(usb.clone())),
        // Still in iBoot: it never took m1n1.
        Err(e) if e.code == Code::Timeout => match session.wait_for(Mode::Recovery, Duration::from_millis(1)) {
            Ok(_) => Err(fail("m1n1 did not start: the device is still in iBoot")),
            Err(_) => Ok(None),
        },
        Err(e) => Err(e),
    }
}

/// m1n1 sent to the device by its boot route and started; `by_itself` tells
/// it to start the installed system without a word from the computer.
fn send_m1n1(executor: &Executor, session: &mut Session<Host>, device: &Device, by_itself: bool) -> Result<()> {
    let image = |m1n1: Vec<u8>| -> Result<Vec<u8>> {
        match by_itself {
            true => orchard_formats::m1n1::autoboot(&m1n1).map_err(Error::from),
            false => Ok(m1n1),
        }
    };
    // Left in Pongo by an earlier start: m1n1's plain build goes there,
    // whatever the route, with no exploit and no DFU round (tools#164).
    let pongo = in_pongo(session);
    let ibss = !pongo && executor.boot_route(&device.board)?.name == "ibss";
    let given = given_m1n1(executor, ibss)?;
    if pongo {
        let m1n1 = match given {
            Some(m1n1) => m1n1,
            None => std::fs::read(executor.download(&executor.orchard_tools()?.m1n1)?)?,
        };
        let _handoff = crate::handoff::begin();
        start_in_pongo(session, &image(m1n1)?)?;
    } else if ibss {
        // A 32-bit board: the m1n1 that starts its installed system.
        let chosen = crate::ibss::arm_m1n1(executor, &device.board, Some(&device.id.0), crate::ibss::ArmUse::Launch)?.map(|(m1n1, _)| m1n1);
        let given = chosen.or(given);
        let _handoff = crate::handoff::begin();
        crate::ibss::start(executor, session, &device.board, None, |m1n1| image(given.unwrap_or_else(|| m1n1.to_vec())))?;
    } else {
        let m1n1 = match given {
            Some(m1n1) => m1n1,
            None => std::fs::read(executor.download(&executor.orchard_tools()?.m1n1)?)?,
        };
        let _handoff = crate::handoff::begin();
        start_image(executor, session, &device.board, &image(m1n1)?)?;
    }
    Ok(())
}

/// The install system by the boot route: palera1n or checkra1n → Pongo →
/// payload → `bootm`, or the `ibss` route with the payload behind m1n1.
/// Never retried by itself: a failure goes back to the flow, which asks for
/// DFU again.
pub fn boot_install_env(executor: &Executor, device: &Device) -> Result<()> {
    boot_install_env_in(executor, &mut session(device)?, device)
}

/// [`boot_install_env`] in a session that follows the device already.
pub fn boot_install_env_in(executor: &Executor, session: &mut Session<Host>, device: &Device) -> Result<()> {
    // Waiting in m1n1's proxy already: the install system goes through it.
    if session.wait_for(Mode::M1n1, Duration::from_millis(1)).is_ok() {
        return install_env_from_proxy(executor, session, device);
    }
    let route = executor.boot_route(&device.board)?;
    if route.name == "ibss" {
        let given = match given_m1n1(executor, true)? {
            Some(given) => Some(given),
            // On a 32-bit board the release's build, kept for the device:
            // the one that starts the system this installs.
            None => match crate::ibss::arm_m1n1(executor, &device.board, Some(&device.id.0), crate::ibss::ArmUse::Install)? {
                Some((m1n1, _)) => Some(m1n1),
                None => release_m1n1_armv7(executor, &device.board)?,
            },
        };
        let _handoff = crate::handoff::begin();
        return crate::ibss::start(executor, session, &device.board, None, |m1n1| payload_behind(executor, device, given.as_deref().unwrap_or(m1n1)));
    }
    // MediaTek's boot ROM: the board's preloader takes the layer's kernel,
    // device tree and initrd with the add-on behind it.
    if route.ends.as_deref() == Some("zimage") {
        let (boot, add_on) = install_files(executor, device)?;
        let (initramfs, bootargs) = install_env::install_parts(&boot, &add_on);
        let catalog = orchard_boards::catalog::Catalog::open(&executor.data()?)?;
        let store = orchard_cache::store::Store::open(Some(executor.cache()))?;
        let linux = crate::zimage::Linux { kernel: &boot.kernel, tree: &boot.tree, initramfs: &initramfs, bootargs: Some(&bootargs) };
        let name = route.name.clone();
        let mut say = |step: &str| orchard_cache::note!("{} {name}: {step}", crate::install::stamp());
        let _handoff = crate::handoff::begin();
        return crate::zimage::boot(&route.name, &catalog, &store, &device.board, session, &linux, &mut say);
    }
    let payload = payload(executor, device)?;
    let _handoff = crate::handoff::begin();
    start_image(executor, session, &device.board, &payload)
}

/// `image` by the board's boot route into Pongo and started there: m1n1,
/// alone or with a system behind it. What follows differs: the install
/// system or Linux shows up on USB by itself, or m1n1 does. bootm's own
/// answer may not come (Pongo is gone once the image runs), so only what
/// shows up next confirms it.
pub fn start_image(executor: &Executor, session: &mut Session<Host>, board: &str, image: &[u8]) -> Result<()> {
    crate::bench::say_device(board, session.device());
    // In Pongo already (an earlier start ended there): it goes on from there.
    if in_pongo(session) {
        return start_in_pongo(session, image);
    }
    let route = executor.boot_route(board)?;
    let with = match route.name.as_str() {
        "palera1n" => Tool::Palera1n,
        "checkra1n" => Tool::Checkra1n,
        other => return Err(Error::new(Code::Unsupported, format!("the {other} route does not go through Pongo"))),
    };
    let pongo_image = executor.pongo_image()?;
    into_pongo(executor, session, &pongo_image, with)?;
    start_in_pongo(session, image)
}

/// Whether the session's device runs Pongo right now: an earlier start (a
/// launch that failed half-way, a tool that ended there) left it there. The
/// session follows the device by its ECID, which Pongo reports as the boot
/// ROM does, so this is the device asked for and no other (tools#164).
pub(crate) fn in_pongo<D: orchard_device::host::Connect>(session: &mut Session<D>) -> bool {
    session.wait_for(Mode::Pongo, Duration::from_millis(1)).is_ok()
}

/// `image` into the Pongo the device runs, started with `bootm`. bootm's own
/// answer may not come (Pongo is gone once the image runs).
fn start_in_pongo<D: orchard_device::host::Connect>(session: &mut Session<D>, image: &[u8]) -> Result<()> {
    let mut pongo = session.pongo()?;
    pongo.send(image, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    let _ = pongo.command("bootm", session.timeout(Duration::from_secs(10))?);
    Ok(())
}

/// The boot arguments of the ramdisk boot through Pongo: the ramdisk is the
/// root (which the kernel patcher of Orchard's Pongo build reads too: it then
/// leaves out palera1n's own ramdisk handling), the kernel log goes to the
/// serial console, and the watchdog is off as in the ibss route's.
/// Without `-restore`, with which the NVMe driver publishes no storage.
/// `orchard-sep=up` is for the ramdisk's program (ramdisk/orchard-ramdisk):
/// Pongo started the Secure Enclave, so the program loads no firmware into it.
const RAMDISK_BOOT_ARGS: &str = "rd=md0 serial=3 wdt=-1 orchard-sep=up";

/// The A7's, in place of [`RAMDISK_BOOT_ARGS`]:
///
/// - `nand-enable-reformat=1`, as Apple's iBoot passes it with a ramdisk:
///   with the ramdisk as the root, iOS 12's storage driver enables writing
///   only with it, and otherwise publishes the storage read-only (IOMedia
///   `Writable` false, j71 on iOS 12.5.8, 2026-12-23).
/// - No `orchard-sep=up`: Pongo's `sep auto` does nothing on the A7, so the
///   program loads the device's own Secure Enclave firmware.
const RAMDISK_BOOT_ARGS_A7: &str = "rd=md0 nand-enable-reformat=1 serial=3 wdt=-1";

/// The boot arguments with the program alone: no `rd=`, so the kernel
/// patcher keeps palera1n's layout (the installed system volume as the root,
/// the ramdisk at /cores, /cores/ploosh as the first process). No launchd
/// runs, so nothing feeds the watchdog: it is off.
///
/// `orchusb=md0` is for the accessory driver alone: the patcher of
/// Orchard's Pongo build has it read that name where it reads `rootdev`, so
/// it sees a boot from a ramdisk and leaves USB Restricted Mode off, as for
/// a restore. With the system volume as the root and without it, USB data
/// stays off until the passcode is entered on a screen that never comes.
/// `rootdev=md0` itself opens USB too, but the storage driver then names the
/// system's container md0 and the loader finds no Preboot volume (J71b,
/// 2026-12-05).
const PROGRAM_BOOT_ARGS: &str = "orchusb=md0 serial=3 wdt=-1 orchard-sep=up";

/// The kernel's boot arguments with Apple's ramdisk as the root.
fn ramdisk_boot_args(soc: &str) -> &'static str {
    match soc {
        "s5l8960x" => RAMDISK_BOOT_ARGS_A7,
        _ => RAMDISK_BOOT_ARGS,
    }
}

/// What starts Pongo for a ramdisk boot: the board's own boot route where it
/// goes through Pongo, else palera1n, which the A7 is too old for.
fn pongo_tool(route: &str, soc: &str) -> Tool {
    match (route, soc) {
        ("checkra1n", _) => Tool::Checkra1n,
        ("palera1n", _) => Tool::Palera1n,
        (_, "s5l8960x") => Tool::Checkra1n,
        _ => Tool::Palera1n,
    }
}

/// What Pongo hands the kernel as its ramdisk.
pub enum Ramdisk<'a> {
    /// Apple's update ramdisk as the root, with the program in it where one
    /// is given; from another firmware's URL where one is given.
    Apple(Option<&'a orchard_boards::ramdisk::Program<'a>>, Option<&'a str>),
    /// The program alone, in a small image of ours: it runs as the first
    /// process on the installed iOS system volume, whose own tools and
    /// libraries it uses. Nothing of Apple's is fetched.
    Program(&'a orchard_boards::ramdisk::Program<'a>),
}

/// The small HFS+ image the kernel patcher mounts at /cores: the program as
/// `ploosh` (what the patched kernel starts in place of launchd), with its
/// token after it, and the folders it mounts volumes and its RAM folder on.
fn program_image(program: &orchard_boards::ramdisk::Program) -> Result<Vec<u8>> {
    use orchard_formats::hfs::{Entry, Kind, Meta};
    let meta = |mode: u16| Meta { owner: 0, group: 0, mode, ..Meta::default() };
    let mut entries = vec![
        Entry { path: "/".into(), meta: meta(0o040755), kind: Kind::Folder },
        Entry { path: "/ploosh".into(), meta: meta(0o100755), kind: Kind::File([program.binary, b"ORCHARD-TOKEN=", program.token.as_bytes()].concat()) },
    ];
    for n in 1..=10 {
        entries.push(Entry { path: format!("/mnt{n}"), meta: meta(0o040755), kind: Kind::Folder });
    }
    let options = orchard_formats::hfs_write::Options {
        name: "orchard".into(),
        block_size: 4096,
        created: 0,
        modified: 0,
        finder: [0; 32],
        min_size: 4 << 20,
        slack: 2 << 20,
    };
    orchard_formats::hfs_write::write(&entries, &options).map_err(|e| Error::new(Code::Format, e.to_string()))
}

/// Experimental, not offered to users: Apple's update ramdisk as the root,
/// through Pongo, on the kernel iBoot loaded from the device (iOS's own).
/// palera1n or checkra1n only starts Pongo, as for a Linux boot; Pongo then
/// brings the Secure Enclave up as it does for palera1n (`sep auto`), takes
/// its kernel patcher (`kpf`, from Orchard's Pongo build) and the ramdisk,
/// and boots. iOS itself never starts.
/// `ipsw`: another firmware's URL for the ramdisk.
pub fn start_ramdisk(
    executor: &Executor,
    session: &mut Session<Host>,
    board: &str,
    kpf: &[u8],
    ramdisk: Ramdisk,
) -> Result<()> {
    crate::bench::say_device(board, session.device());
    let say = |message: &str| {
        orchard_cache::note!("{} pongo: {message}", crate::install::stamp());
        orchard_cache::runlog::shown("orchard", &format!("pongo: {message}"));
    };
    let route = executor.boot_route(board)?;
    // Everything is made before the device is touched.
    let catalog = orchard_boards::catalog::Catalog::open(&executor.data()?)?;
    let entry = catalog.board(board)?;
    let soc = catalog.board_chip(&entry)?.soc;
    let with = pongo_tool(&route.name, &soc);
    let store = orchard_cache::store::Store::open(Some(executor.cache()))?;
    let (ramdisk, boot_args) = match ramdisk {
        Ramdisk::Apple(program, ipsw) => {
            say("Fetching Apple's update ramdisk");
            let fetched = match ipsw {
                Some(url) => orchard_boards::ramdisk::fetch_url(&store, &entry, url)?,
                None => {
                    let plan = orchard_boards::boot_firmware::Plan::new(&catalog, &entry, Some("iboot"))?;
                    orchard_boards::ramdisk::fetch(&store, &entry, plan.firmware())?
                }
            };
            (orchard_boards::ramdisk::raw(&fetched, program)?, ramdisk_boot_args(&soc))
        }
        Ramdisk::Program(program) => (program_image(program)?, PROGRAM_BOOT_ARGS),
    };
    let pongo_image = executor.pongo_image()?;

    let _usb = UsbWatch::start();
    // Pongo may run already, started by another loader: then nothing enters
    // the boot ROM here.
    if in_pongo(session) {
        say("Pongo runs already: starting from there");
    } else {
        into_pongo(executor, session, &pongo_image, with)?;
    }
    let mut pongo = session.pongo()?;
    // What Pongo printed while it started.
    pongo_wait(pongo.as_mut(), session, 10)?;
    // palera1n's order (its pongo_helper).
    for command in ["fuse lock", "sep auto"] {
        say(command);
        pongo.command(command, session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
        pongo_wait(pongo.as_mut(), session, 60)?;
    }
    say("Sending the kernel patcher");
    pongo.send(kpf, session.timeout(Duration::from_secs(60))?).map_err(usb::error)?;
    // The shell is busy for a moment after an upload (seen on the J71b: the
    // next command was refused).
    pongo_wait(pongo.as_mut(), session, 30)?;
    pongo.command("modload", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    pongo_wait(pongo.as_mut(), session, 30)?;
    say(&format!("Sending the ramdisk ({} KiB)", ramdisk.len() >> 10));
    pongo.send(&ramdisk, session.timeout(Duration::from_secs(600))?).map_err(usb::error)?;
    pongo_wait(pongo.as_mut(), session, 60)?;
    pongo.command("ramdisk", session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    // Without a ramdisk the patched kernel hangs where it mounts one: stop here.
    if pongo_wait(pongo.as_mut(), session, 60)?.contains("please upload a ramdisk") {
        return Err(fail("Pongo did not take the ramdisk"));
    }
    pongo.command(&format!("xargs {boot_args}"), session.timeout(Duration::from_secs(10))?).map_err(usb::error)?;
    pongo_wait(pongo.as_mut(), session, 10)?;
    say("Starting iOS's kernel with the ramdisk");
    // Pongo is gone once the kernel runs: what shows up on USB next
    // (Apple's restore mode) confirms the start.
    let _ = pongo.command("bootx", session.timeout(Duration::from_secs(10))?);
    Ok(())
}

/// Waits until Pongo's shell is idle again, with what it printed meanwhile
/// in the run log.
fn pongo_wait(pongo: &mut dyn orchard_device::host::PongoShell, session: &Session<Host>, seconds: u64) -> Result<String> {
    let until = Instant::now() + Duration::from_secs(seconds);
    let mut printed = String::new();
    loop {
        let output = pongo.output(session.timeout(Duration::from_secs(5))?).map_err(usb::error)?;
        for line in output.text.lines().filter(|line| !line.trim().is_empty()) {
            orchard_cache::note!("{} pongo: | {line}", crate::install::stamp());
        }
        printed.push_str(&output.text);
        if !output.busy && output.text.is_empty() {
            return Ok(printed);
        }
        if Instant::now() > until {
            return Err(fail("Pongo is still busy with the last command"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod program_image {
    #[test]
    fn carries_the_program_as_ploosh_with_its_token_and_the_mount_folders() {
        let program = orchard_boards::ramdisk::Program { binary: b"macho", token: "ab", trusted: &[], whole: None };
        let image = super::program_image(&program).unwrap();
        assert!(image.len() >= 4 << 20);
        let mut volume = orchard_formats::hfs::Volume::open(image.as_slice(), 0).unwrap();
        let entries = volume.entries().unwrap();
        let ploosh = entries.iter().find(|e| e.path == "/ploosh").unwrap();
        assert_eq!(ploosh.kind, orchard_formats::hfs::Kind::File(b"machoORCHARD-TOKEN=ab".to_vec()));
        assert_eq!(ploosh.meta.mode, 0o100755);
        assert!(entries.iter().any(|e| e.path == "/mnt10" && e.kind == orchard_formats::hfs::Kind::Folder));
        if let Ok(path) = std::env::var("ORCHARD_WRITE_PROGRAM_IMAGE") {
            std::fs::write(path, &image).unwrap();
        }
    }
}

#[cfg(test)]
mod ramdisk_boot {
    use super::*;

    #[test]
    fn the_a7_gets_writable_storage_and_loads_its_own_secure_enclave() {
        let a7 = ramdisk_boot_args("s5l8960x");
        assert!(a7.split(' ').any(|arg| arg == "nand-enable-reformat=1"));
        assert!(!a7.contains("orchard-sep"));
        assert!(a7.split(' ').any(|arg| arg == "rd=md0"), "the kernel patcher looks for it");
        for soc in ["t8010", "t8011", "t8015"] {
            assert_eq!(ramdisk_boot_args(soc), RAMDISK_BOOT_ARGS);
        }
    }

    #[test]
    fn checkra1n_starts_pongo_on_the_a7_and_palera1n_on_the_rest() {
        assert!(pongo_tool("ibss", "s5l8960x") == Tool::Checkra1n);
        assert!(pongo_tool("ibss", "t8010") == Tool::Palera1n);
        assert!(pongo_tool("checkra1n", "t8010") == Tool::Checkra1n);
        assert!(pongo_tool("palera1n", "t8015") == Tool::Palera1n);
    }
}

#[cfg(test)]
mod palera1n_errors {
    use super::*;

    #[test]
    fn a_tool_is_named_with_its_version() {
        assert_eq!(labelled("palera1n", "https://github.com/palera1n/palera1n/releases/download/v2.4"), "palera1n 2.4");
        assert_eq!(labelled("checkra1n", "https://assets.checkra.in/downloads/preview/0.1337.3"), "checkra1n 0.1337.3");
    }

    /// A tool's output reaches the run log while the tool still runs, whole
    /// lines only and without colors; the rest when it is finished.
    #[test]
    fn a_tools_output_is_copied_into_the_run_log_as_it_appears() {
        let dir = std::env::temp_dir().join(format!("orchard-follow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = orchard_cache::runlog::start_at(&dir.join("run.log"), "test").unwrap().to_owned();
        let tool = dir.join("tool.log");
        std::fs::write(&tool, "\x1b[36mCheckmate!\x1b[0m\r\nhalf a li").unwrap();
        let follow = Follow::start(tool.clone(), "follow-fixture 1".into());
        std::thread::sleep(Duration::from_millis(300));
        let said = |text: &str| -> Vec<String> { text.lines().filter_map(|l| l.split_once("] [follow-fixture 1] ").map(|(_, t)| t.to_owned())).collect() };
        assert_eq!(said(&std::fs::read_to_string(&run).unwrap()), ["Checkmate!"]);
        std::fs::write(&tool, "\x1b[36mCheckmate!\x1b[0m\r\nhalf a line\nthe end").unwrap();
        follow.finish();
        assert_eq!(said(&std::fs::read_to_string(&run).unwrap()), ["Checkmate!", "half a line", "the end"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_error_line_without_colors() {
        let dir = std::env::temp_dir().join(format!("orchard-chain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("palera1n.log");
        // palera1n 3.0 beta, colored.
        std::fs::write(&log, " \x1b[38;5;47m[2026/11/25 00:12:08]\x1b[0m  \x1b[38;5;196m\x1b[1m<Error>\x1b[22m\x1b[0m STAGE_YOLODFU failed (rv=0, reason=)\n").unwrap();
        assert_eq!(last_error(&log).as_deref(), Some("palera1n: STAGE_YOLODFU failed (rv=0, reason=)"));
        // palera1n 2.4: the last of several.
        std::fs::write(&log, " - [11/25/26 05:07:45] <Error>: Failed issuing asynchronous upload! 13\n - [11/25/26 05:07:45] <Error>: Unable to perform checkm8: ffffffff (error code: -status_exploit)\n - [11/25/26 05:07:45] <Verbose>: DFU mode device disconnected\n").unwrap();
        assert_eq!(last_error(&log).as_deref(), Some("palera1n: Unable to perform checkm8: ffffffff (error code: -status_exploit)"));
        std::fs::write(&log, "no errors here\n").unwrap();
        assert_eq!(last_error(&log), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readable_lines_from_both_palera1n_versions() {
        let beta = " \x1b[38;5;47m[2026/11/25 03:56:42]\x1b[0m  \x1b[38;5;51m\x1b[1m<Log>\x1b[22m\x1b[0m Found DFU mode device\n:: Made by: asdfugil\n [2026/11/25 03:56:43]  <Log> Checkmate?\n";
        assert_eq!(readable(beta, 10), vec!["03:56:42  Found DFU mode device", "03:56:43  Checkmate?"]);
        let v24 = " - [11/25/26 05:07:01] <Info>: Setting up the exploit\n - [11/25/26 05:07:02] <Verbose>: UaF race: heuristic strategy failed, setup packet was not accepted\n - [11/25/26 05:07:03] <Verbose>: UaF race: heuristic strategy failed, setup packet was not accepted\n - [11/25/26 05:07:45] <Error>: Unable to perform checkm8: ffffffff\n";
        assert_eq!(
            readable(v24, 10),
            vec!["05:07:01  Setting up the exploit", "05:07:02  UaF race: heuristic strategy failed, setup packet was not accepted (×2)", "05:07:45  Error: Unable to perform checkm8: ffffffff"]
        );
        assert_eq!(readable(v24, 1), vec!["05:07:45  Error: Unable to perform checkm8: ffffffff"]);
    }

    #[test]
    fn readable_lines_from_checkra1n_0_1337() {
        // orchard#54 (2026-12-14): each entry on two lines, the message on the second.
        let log = "#\n# Checkra1n 0.1337.3\n#\n | - [12/14/26 18:18:49] <Info> src/stage1/checkrain.c:272:PerformCheckm8(): \n | ----> Setting up the exploit\n -\n | - [12/14/26 18:18:49] <Verbose> src/stage1/darwin/usb_primitives.c:89:DFUUseAfterFreeRace(): \n | ----> Entered initial checkm8 state after 1 steps\n -\n | - [12/14/26 18:19:20] <Error> src/stage1/checkrain.c:300:PerformCheckm8(): \n | ----> Unable to perform checkm8\n -\n";
        let lines = readable(log, 10);
        assert_eq!(lines, vec!["18:18:49  Setting up the exploit", "18:18:49  Entered initial checkm8 state after 1 steps", "18:19:20  Error: Unable to perform checkm8"]);
        assert_eq!(orchard_flow::start_stage(&lines[..2]), Some("Setting up the exploit"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checkra1n.log");
        std::fs::write(&path, log).unwrap();
        assert_eq!(last_error(&path).as_deref(), Some("palera1n: Unable to perform checkm8"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool played by the shell: `script` is what it does.
    fn tool(script: &str) -> crate::terminal::Terminal {
        crate::terminal::command(std::path::Path::new("/bin/sh"), &["-c", script])
    }

    fn log(dir: &tempfile::TempDir) -> (std::fs::File, std::path::PathBuf) {
        let path = dir.path().join("tool.log");
        (std::fs::File::create(&path).unwrap(), path)
    }

    fn watch(limit: Duration, question: Option<Duration>) -> Watch<'static> {
        Watch { label: "tool", limit, question, clean: strip_ansi, answers: &[] }
    }

    #[test]
    fn each_line_of_stdout_and_stderr_reaches_say() {
        let dir = tempfile::tempdir().unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let ran = run_followed(
            tool("echo 'Logging in'; echo 'Error: no device' >&2; printf '\\033[32mdone\\033[0m'"),
            log(&dir),
            &watch(Duration::from_secs(20), Some(Duration::from_secs(5))),
            &|line| said.borrow_mut().push(line.to_owned()),
        )
        .unwrap();
        assert!(matches!(ran.ended, Ended::Exited(s) if s.success()), "{:?}", ran.ended);
        assert_eq!(*said.borrow(), ["Logging in", "Error: no device", "done"]);
        assert_eq!(ran.lines, ["Logging in", "Error: no device", "done"]);
    }

    #[test]
    fn a_progress_counter_is_told_once_not_every_step() {
        let dir = tempfile::tempdir().unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        run_followed(tool("for i in 1 2 3 4 5; do printf 'Installing %s%%\\r' $i; done; echo; echo Installed"), log(&dir), &watch(Duration::from_secs(20), None), &|line| {
            said.borrow_mut().push(line.to_owned())
        })
        .unwrap();
        assert_eq!(*said.borrow(), ["Installing 1%", "Installed"]);
    }

    #[test]
    fn the_time_limit_stops_the_tool_and_keeps_its_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let ran = run_followed(tool("echo 'Installing'; echo 'Waiting for the device'; exec sleep 60"), log(&dir), &watch(Duration::from_secs(1), None), &|_| {}).unwrap();
        assert!(matches!(ran.ended, Ended::TimedOut), "{:?}", ran.ended);
        assert!(started.elapsed() < Duration::from_secs(10), "stopped at once, not after the sleep");
        assert_eq!(ran.last(1), "Waiting for the device");
    }

    #[test]
    fn a_question_nobody_answers_ends_the_tool_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run_followed(
            tool("echo 'Installing'; printf 'Revoke the old certificate? '; exec sleep 60"),
            log(&dir),
            &watch(Duration::from_secs(30), Some(Duration::from_millis(300))),
            &|_| {},
        )
        .unwrap();
        match ran.ended {
            Ended::Asked(question) => assert_eq!(question, "Revoke the old certificate?"),
            other => panic!("not asked: {other:?}"),
        }
    }

    /// xtool in the installer window: its prompt reads the input's end,
    /// it prints "Cancelled." and fails (tools#129).
    #[test]
    fn a_question_the_tool_cancels_by_itself_is_surfaced() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run_followed(
            tool("echo 'Installing'; printf 'A certificate exists already. Revoke it? [y/n] '; read a; echo 'Cancelled.'; exit 1"),
            log(&dir),
            &watch(Duration::from_secs(20), Some(Duration::from_secs(5))),
            &|_| {},
        )
        .unwrap();
        match ran.ended {
            Ended::Asked(question) => assert_eq!(question, "A certificate exists already. Revoke it? [y/n]"),
            other => panic!("not asked: {other:?}"),
        }
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(gave_up_asking(&lines(&["Signing", "Trust this device? Cancelled."])).as_deref(), Some("Trust this device?"));
        assert_eq!(gave_up_asking(&lines(&["Trust this device?", "Cancelled."])).as_deref(), Some("Trust this device?"));
        assert_eq!(gave_up_asking(&lines(&["Signing", "Error: no device found"])), None);
        assert_eq!(gave_up_asking(&lines(&["Installed: 3 files copied to the device"])), None);
    }

    #[test]
    fn questions_and_lines_are_told_apart() {
        assert!(is_question("Password:") && is_question("Trust? ") && is_question("Go on [y/N]"));
        assert!(!is_question("Installing 40%") && !is_question("Logging in..."));
        assert_eq!(plain("^D\u{8}\u{8}\u{1b}[1mInstalling\u{1b}[0m\u{7}\r\n"), "Installing\r\n");
        assert_eq!(split_lines("one\r\ntwo\rthree"), (vec!["one".to_owned(), "two".to_owned()], "three".to_owned()));
    }
}

/// A device left in Pongo by an earlier start: m1n1 goes into that Pongo
/// and starts, with no exploit and no DFU round (tools#164). USB is played
/// by fakes that record what is sent.
#[cfg(test)]
mod from_pongo {
    use super::*;
    use orchard_device::host::{Connect, DfuMode, M1n1Proxy, PongoShell, RecoveryMode};
    use orchard_usb::pongo::Output;
    use orchard_usb::{Discovery, Sent};
    use std::sync::{Arc, Mutex};

    const J85: &str = "CPID:8960 BDID:0A ECID:000012345678ABCD SRTG:[PongoOS-2.6.3-e98323f8]";

    /// What the fake Pongo was sent, in order.
    type Sends = Arc<Mutex<Vec<String>>>;

    struct Usb {
        listed: Vec<orchard_usb::Device>,
        sent: Sends,
    }

    struct Shell(Sends);

    impl PongoShell for Shell {
        fn output(&mut self, _: Duration) -> std::result::Result<Output, orchard_usb::Error> {
            Ok(Output { busy: false, text: String::new() })
        }
        fn send(&mut self, image: &[u8], _: Duration) -> std::result::Result<(), orchard_usb::Error> {
            self.0.lock().unwrap().push(format!("send {}", String::from_utf8_lossy(image)));
            Ok(())
        }
        fn command(&mut self, command: &str, _: Duration) -> std::result::Result<Sent, orchard_usb::Error> {
            self.0.lock().unwrap().push(command.to_owned());
            // Pongo is gone once the image runs: its answer may not come.
            Ok(Sent::Unconfirmed)
        }
    }

    impl Discovery for Usb {
        fn list(&mut self) -> std::result::Result<Vec<orchard_usb::Device>, orchard_usb::Error> {
            Ok(self.listed.clone())
        }
    }

    impl Connect for Usb {
        fn dfu(&mut self, _: &orchard_usb::Device) -> std::result::Result<Box<dyn DfuMode>, orchard_usb::Error> {
            panic!("nothing goes through DFU mode")
        }
        fn recovery(&mut self, _: &orchard_usb::Device) -> std::result::Result<Box<dyn RecoveryMode>, orchard_usb::Error> {
            panic!("nothing goes through recovery mode")
        }
        fn pongo(&mut self, device: &orchard_usb::Device) -> std::result::Result<Box<dyn PongoShell>, orchard_usb::Error> {
            assert_eq!(device.mode, Mode::Pongo);
            Ok(Box::new(Shell(self.sent.clone())))
        }
        fn m1n1(&mut self, _: &orchard_usb::Device) -> std::result::Result<Box<dyn M1n1Proxy>, orchard_usb::Error> {
            panic!("m1n1 is not opened here")
        }
    }

    fn usb(mode: Mode, serial: &str, location: &str) -> orchard_usb::Device {
        orchard_usb::Device {
            approval_pending: false,
            mode,
            system: None,
            location: location.into(),
            address: 1,
            product: None,
            identity: orchard_usb::Identity::parse(serial),
        }
    }

    /// A session on the device with this ECID, as the flow's start opens it.
    fn session(listed: Vec<orchard_usb::Device>, ecid: &str) -> (Result<Session<Usb>>, Sends, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let sent = Sends::default();
        let selector = Selector { ecid: Some(ecid.into()), location: None, mode: None, ..Default::default() };
        (Session::start_in(dir.path(), Usb { listed, sent: sent.clone() }, &selector, None), sent, dir)
    }

    #[test]
    fn the_device_in_pongo_gets_m1n1_and_bootm() {
        let (session, sent, _dir) = session(vec![usb(Mode::Pongo, J85, "port-1")], "12345678abcd");
        let mut session = session.unwrap();
        assert!(in_pongo(&mut session));
        start_in_pongo(&mut session, b"m1n1").unwrap();
        assert_eq!(*sent.lock().unwrap(), ["send m1n1", "bootm"]);
    }

    #[test]
    fn a_device_in_dfu_mode_is_not_taken_for_one_in_pongo() {
        let dfu = "CPID:8960 BDID:0A ECID:000012345678ABCD SRTG:[iBoot-1704.10]";
        let (session, sent, _dir) = session(vec![usb(Mode::Dfu, dfu, "port-1")], "12345678abcd");
        assert!(!in_pongo(&mut session.unwrap()));
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn another_device_in_pongo_is_never_the_one_asked_for() {
        let other = "CPID:8960 BDID:0A ECID:00000000000000B2 SRTG:[PongoOS-2.6.3-e98323f8]";
        let (session, sent, _dir) = session(vec![usb(Mode::Pongo, other, "port-2")], "12345678abcd");
        assert!(session.is_err(), "its ECID is not the one asked for");
        assert!(sent.lock().unwrap().is_empty());
    }
}
