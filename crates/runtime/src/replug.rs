//! Following the device after checkm8, from the tool's log (palera1n's and
//! checkra1n's, which say it in the same words, and gaster's): whether it came
//! back, and (Linux) resetting its USB port when it does not (orchard's
//! `apple/replug.py`, from OrchardLinux/cli#11). The replug dialog
//! (chain.rs) uses the same reading.
//!
//! After "Checkmate!" the device drops off USB and must come back in download
//! mode. On some Linux hosts it never does until the cable is replugged at
//! the device within palera1n's 20-second window; disabling and re-enabling
//! the hub port forces the re-detection (on a J71b the device came back 4 s
//! after a reset where three bare attempts never did). A device that comes
//! back by itself can take its time (an iPhone 8 Plus: 6.7 s after
//! "Checkmate!", every time), and a reset before that throws it off, so the
//! first reset waits 10 s. The port's `disable`
//! control is root-only; the udev rule of the USB access setup makes it
//! writable for the USB group while a device is in DFU. Without it, and on
//! macOS, nothing happens.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// palera1n 2.4 prints "Checkmate!", then a line when the device drops off.
// 3.0 prints "Checkmate?" and no drop line, so its wait starts there.
const CHECKMATE_2: &str = "Checkmate!";
const CHECKMATE_3: &str = "Checkmate?";
const DISCONNECTED: &str = "DFU mode device disconnected";
// palera1n 3 sends Pongo in download mode; the device drops off and comes
// back running it.
const PONGO_SENT: &str = "Sending pongo image";
const DROPS: [&str; 3] = [CHECKMATE_2, CHECKMATE_3, PONGO_SENT];
const RETURNED: [&str; 4] = ["Entered download mode", "Download mode device found", "Found download mode device", "Found pongo mode device"];

/// How long to wait before and between resets.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// After palera1n 2.4's drop line.
    pub settle: Duration,
    /// After palera1n 3.0's "Checkmate?", which comes before the drop.
    pub settle_3: Duration,
    pub off: Duration,
    pub wait: Duration,
    pub attempts: u32,
}

/// TIMING with ORCHARD_PORT_RESET_SECONDS as the wait before the reset.
pub fn timing() -> Timing {
    match crate::flags::port_reset() {
        Some(wait) if !wait.is_zero() => Timing { settle: wait, settle_3: wait, ..TIMING },
        _ => TIMING,
    }
}

pub const TIMING: Timing = Timing {
    settle: Duration::from_secs(10),
    settle_3: Duration::from_secs(10),
    off: Duration::from_millis(500),
    wait: Duration::from_secs(5),
    attempts: 3,
};

/// The writable `disable` control of the port a device is on, from its
/// location (`BUS-PORT.PORT…`, the sysfs device name). None on macOS, whose
/// locations are IOKit numbers, and where the control is not writable.
pub fn port_control(location: &str, sysfs: &Path) -> Option<PathBuf> {
    if location.starts_with("0x") || location.is_empty() || location.contains('/') {
        return None;
    }
    let control = sysfs.join(location).join("port").canonicalize().ok()?.join("disable");
    let writable = std::fs::OpenOptions::new().write(true).open(&control).is_ok();
    writable.then_some(control)
}

/// Where `needle` is in `text`, in bytes.
fn find(text: &[u8], needle: &str) -> Option<usize> {
    text.windows(needle.len()).position(|w| w == needle.as_bytes())
}

/// The log from byte `from` on, from the first drop there on: its offset in
/// the log and its text. The device drops after checkm8, and again once
/// palera1n 3 has sent Pongo (it then waits for Pongo on USB).
fn after_drop(log: &Path, from: usize) -> Option<(usize, Vec<u8>)> {
    let bytes = std::fs::read(log).ok()?;
    let text = bytes.get(from..)?;
    let at = DROPS.iter().filter_map(|d| find(text, d)).min()?;
    Some((from + at, text[at..].to_vec()))
}

/// Where the device came back after the first drop from byte `from` on: the
/// offset in the log just past the line's words, where the next drop is
/// looked for.
pub(crate) fn returned_at(log: &Path, from: usize) -> Option<usize> {
    let (at, text) = after_drop(log, from)?;
    RETURNED.iter().filter_map(|r| find(&text, r).map(|i| at + i + r.len())).min()
}

/// The device came back after checkm8.
pub(crate) fn returned(log: &Path) -> bool {
    returned_at(log, 0).is_some()
}

/// Whether the wait for the device starts after the first drop from byte
/// `from` on, and how long it is.
pub(crate) fn dropped(log: &Path, from: usize, timing: Timing) -> Option<Duration> {
    let (_, text) = after_drop(log, from)?;
    if text.starts_with(CHECKMATE_2.as_bytes()) {
        find(&text, DISCONNECTED).map(|_| timing.settle)
    } else {
        Some(timing.settle_3)
    }
}

/// Where the device is, by the tool's log so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Away {
    /// On USB, as far as the log says.
    No,
    /// Dropped off and not back yet.
    Yes,
    /// Back just now: the next read follows the next drop.
    Back,
}

/// Follows a tool's log one drop at a time: each time the device comes back,
/// the next read looks only at what the log says after that (orchard#686:
/// PongoOS sent, but it never shows up on USB, is a stall of its own).
#[derive(Debug, Default)]
pub(crate) struct Drops {
    from: usize,
}

impl Drops {
    pub(crate) fn read(&mut self, log: &Path, timing: Timing) -> Away {
        if dropped(log, self.from, timing).is_none() {
            return Away::No;
        }
        match returned_at(log, self.from) {
            Some(end) => {
                self.from = end;
                Away::Back
            }
            None => Away::Yes,
        }
    }
}

/// Waits up to `limit` for `condition`; false when stopped first.
fn await_until(stop: &AtomicBool, limit: Duration, condition: impl Fn() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if condition() {
            return true;
        }
        if stop.load(Ordering::Relaxed) || Instant::now() >= end {
            return condition();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What the port reset did during the current palera1n run, for the
/// Details panel (cleared when a watch starts).
static NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn clear_notes() {
    if let Ok(mut n) = NOTES.lock() {
        n.clear();
    }
}

pub fn notes() -> Vec<String> {
    NOTES.lock().map(|n| n.clone()).unwrap_or_default()
}

fn note(text: &str) {
    if let Ok(mut n) = NOTES.lock() {
        n.push(text.to_owned());
    }
}

/// A step of the port reset, into the run log.
fn step(text: &str) {
    orchard_cache::runlog::line("orchard", text);
}

// gaster looks for the device anew after each of its stages.
const GASTER_WAITING: &str = "Waiting for the USB handle";
const GASTER_FOUND: &str = "Found the USB handle";

/// Whether gaster, by what it said in `log` from byte `from` on, is looking
/// for the device and has not found it.
pub(crate) fn gaster_waiting(log: &Path, from: u64) -> bool {
    let Ok(bytes) = std::fs::read(log) else { return false };
    let text = String::from_utf8_lossy(bytes.get(from as usize..).unwrap_or_default()).into_owned();
    match (text.rfind(GASTER_WAITING), text.rfind(GASTER_FOUND)) {
        (Some(waiting), Some(found)) => waiting > found,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Watches palera1n's or checkra1n's log until stopped; resets the port when
/// the device dropped after checkm8 and did not come back. Returns the
/// number of resets. The port is always enabled again.
pub fn watch(log: &Path, control: &Path, stop: &AtomicBool, timing: Timing) -> u32 {
    if let Ok(mut n) = NOTES.lock() {
        n.clear();
    }
    watch_with(&|| dropped(log, 0, timing), &|| returned(log), control, stop, timing)
}

/// The same for gaster, whose lines are in the run log `log` from byte
/// `from` on: every time it looks for the device and does not find it.
pub fn watch_gaster(log: &Path, mut from: u64, control: &Path, stop: &AtomicBool, timing: Timing) -> u32 {
    if let Ok(mut n) = NOTES.lock() {
        n.clear();
    }
    let mut resets = 0;
    while !stop.load(Ordering::Relaxed) {
        resets += watch_with(&|| gaster_waiting(log, from).then_some(timing.settle), &|| !gaster_waiting(log, from), control, stop, timing);
        from = std::fs::metadata(log).map_or(from, |m| m.len());
    }
    resets
}

/// One drop: waits for `dropped` to say the device is gone (and how long to
/// give it), then for `returned`, resetting the port when it stays away.
fn watch_with(dropped: &dyn Fn() -> Option<Duration>, returned: &dyn Fn() -> bool, control: &Path, stop: &AtomicBool, timing: Timing) -> u32 {
    let settle = loop {
        if stop.load(Ordering::Relaxed) {
            return 0;
        }
        if let Some(settle) = dropped() {
            break settle;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let since = Instant::now();
    step(&format!("USB port reset: the device dropped after the exploit; waiting {:.1} s for it to come back", settle.as_secs_f64()));
    if await_until(stop, settle, returned) {
        step(&format!("USB port reset: not needed, the device came back by itself after {:.1} s", since.elapsed().as_secs_f64()));
        return 0;
    }
    let mut resets = 0;
    for _ in 0..timing.attempts {
        if stop.load(Ordering::Relaxed) {
            return resets;
        }
        if let Err(e) = std::fs::write(control, "1") {
            step(&format!("USB port reset: the port could not be switched off ({e})"));
            return resets;
        }
        std::thread::sleep(timing.off);
        if let Err(e) = std::fs::write(control, "0") {
            step(&format!("USB port reset: the port could not be switched on again ({e})"));
            return resets;
        }
        resets += 1;
        note(&format!("USB port reset by the installer ({resets})"));
        step(&format!("USB port reset {resets}: {} off and on again, {:.1} s after the device dropped", control.display(), since.elapsed().as_secs_f64()));
        if await_until(stop, timing.wait, returned) {
            step(&format!("USB port reset {resets}: the device came back, {:.1} s after it dropped", since.elapsed().as_secs_f64()));
            return resets;
        }
    }
    step(&format!("USB port reset: gave up after {resets} resets, the device did not come back"));
    resets
}

/// A watcher running alongside palera1n.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<u32>,
}

impl Watcher {
    pub fn start(log: PathBuf, control: PathBuf) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || watch(&log, &control, &flag, timing()));
        Watcher { stop, thread }
    }

    /// Beside gaster, whose lines are in the run log `log` from `from` on.
    pub fn start_gaster(log: PathBuf, from: u64, control: PathBuf) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || watch_gaster(&log, from, &control, &flag, timing()));
        Watcher { stop, thread }
    }

    /// Stops watching; the number of resets it made.
    pub fn finish(self) -> u32 {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Timing = Timing {
        settle: Duration::from_millis(200),
        settle_3: Duration::from_millis(200),
        off: Duration::from_millis(10),
        wait: Duration::from_millis(300),
        attempts: 3,
    };

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orchard-replug-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn gaster_is_followed_each_time_it_looks_for_the_device() {
        let d = dir("gaster");
        let (log, control) = (d.join("log"), d.join("disable"));
        std::fs::write(&control, "0").unwrap();
        // Earlier lines of the run log are not this run's.
        let before = "[gaster] [libusb] Waiting for the USB handle with VID: 0x5AC, PID: 0x1227\n";
        std::fs::write(&log, before).unwrap();
        let from = before.len() as u64;
        assert!(!gaster_waiting(&log, from));
        let found = format!("{before}[gaster] [libusb] Waiting for the USB handle with VID: 0x5AC, PID: 0x1227\n[gaster] Found the USB handle.\n[gaster] Stage: RESET\n");
        std::fs::write(&log, &found).unwrap();
        assert!(!gaster_waiting(&log, from));
        // It looks again and the device stays away: the port is reset.
        std::fs::write(&log, format!("{found}[gaster] [libusb] Waiting for the USB handle with VID: 0x5AC, PID: 0x1227\n")).unwrap();
        assert!(gaster_waiting(&log, from));
        let stop = AtomicBool::new(false);
        let resets = std::thread::scope(|scope| {
            let watching = scope.spawn(|| watch_gaster(&log, from, &control, &stop, FAST));
            std::thread::sleep(Duration::from_millis(1500));
            stop.store(true, Ordering::Relaxed);
            watching.join().unwrap()
        });
        assert_eq!(resets, FAST.attempts);
        assert_eq!(std::fs::read_to_string(&control).unwrap(), "0", "the port is on again");
    }

    #[test]
    fn a_device_that_returns_by_itself_is_left_alone() {
        let d = dir("returns");
        let (log, control) = (d.join("log"), d.join("disable"));
        std::fs::write(&log, "Checkmate!\nDFU mode device disconnected\nEntered download mode\n").unwrap();
        std::fs::write(&control, "0").unwrap();
        assert_eq!(watch(&log, &control, &AtomicBool::new(false), FAST), 0);
    }

    #[test]
    fn a_device_that_stays_away_gets_its_port_reset_until_it_returns() {
        let d = dir("reset");
        let (log, control) = (d.join("log"), d.join("disable"));
        std::fs::write(&log, "Checkmate!\nDFU mode device disconnected\n").unwrap();
        std::fs::write(&control, "0").unwrap();
        // The port stays off long enough to be seen off; the device returns
        // only once it has been, however slowly the watcher got there.
        let timing = Timing { off: Duration::from_millis(300), ..FAST };
        let (l, c) = (log.clone(), control.clone());
        let t = std::thread::spawn(move || watch(&l, &c, &AtomicBool::new(false), timing));
        let end = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&control).unwrap() != "1" {
            assert!(Instant::now() < end, "the port was never switched off");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(&log, "Checkmate!\nDFU mode device disconnected\nDownload mode device found\n").unwrap();
        assert_eq!(t.join().unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&control).unwrap(), "0", "the port is enabled again");
    }

    #[test]
    fn it_gives_up_after_three_resets() {
        let d = dir("giveup");
        let (log, control) = (d.join("log"), d.join("disable"));
        std::fs::write(&log, "Checkmate!\nDFU mode device disconnected\n").unwrap();
        std::fs::write(&control, "0").unwrap();
        assert_eq!(watch(&log, &control, &AtomicBool::new(false), FAST), 3);
    }

    #[test]
    fn palera1n_3_logs_are_followed_from_checkmate() {
        let d = dir("p3");
        let (log, control) = (d.join("log"), d.join("disable"));
        std::fs::write(&log, "Checkmate?\nFound download mode device\n").unwrap();
        std::fs::write(&control, "0").unwrap();
        assert_eq!(watch(&log, &control, &AtomicBool::new(false), FAST), 0);
        std::fs::write(&log, "Found DFU mode device\nCheckmate?\n").unwrap();
        assert_eq!(watch(&log, &control, &AtomicBool::new(false), FAST), 3);
    }

    #[test]
    fn each_drop_is_followed_on_its_own() {
        let d = dir("drops");
        let log = d.join("log");
        let mut drops = Drops::default();
        std::fs::write(&log, "Found DFU mode device\n").unwrap();
        assert_eq!(drops.read(&log, FAST), Away::No);
        // checkm8: the device drops off and comes back in download mode.
        let checkmate = "Found DFU mode device\nCheckmate?\n";
        std::fs::write(&log, checkmate).unwrap();
        assert_eq!(drops.read(&log, FAST), Away::Yes);
        let back = format!("{checkmate}Found download mode device\n");
        std::fs::write(&log, &back).unwrap();
        assert_eq!(drops.read(&log, FAST), Away::Back);
        assert_eq!(drops.read(&log, FAST), Away::No, "the first drop is over");
        // Pongo sent: away again, until Pongo shows up (orchard#686).
        let sent = format!("{back}Sending pongo image\n");
        std::fs::write(&log, &sent).unwrap();
        assert_eq!(drops.read(&log, FAST), Away::Yes);
        assert_eq!(drops.read(&log, FAST), Away::Yes);
        std::fs::write(&log, format!("{sent}Found pongo mode device\nThank you for using palera1n!\n")).unwrap();
        assert_eq!(drops.read(&log, FAST), Away::Back);
        assert_eq!(drops.read(&log, FAST), Away::No);
    }

    #[test]
    fn both_drops_already_in_the_log_are_read_one_after_the_other() {
        let d = dir("drops-both");
        let log = d.join("log");
        std::fs::write(&log, "Checkmate!\nDFU mode device disconnected\nEntered download mode\nDownload mode device found\nBooting PongoOS...\n").unwrap();
        let mut drops = Drops::default();
        assert_eq!(drops.read(&log, FAST), Away::Back);
        // palera1n 2.4's later "found" line belongs to the same return.
        assert_eq!(drops.read(&log, FAST), Away::No);
        std::fs::write(&log, "Checkmate?\nFound download mode device\nSending pongo image\n").unwrap();
        let mut drops = Drops::default();
        assert_eq!(drops.read(&log, FAST), Away::Back);
        assert_eq!(drops.read(&log, FAST), Away::Yes, "Pongo sent and not on USB");
    }

    #[test]
    fn palera1n_2_waits_for_its_drop_line() {
        let d = dir("p2-drop");
        let log = d.join("log");
        std::fs::write(&log, "Checkmate!\n").unwrap();
        assert_eq!(dropped(&log, 0, FAST), None);
        assert_eq!(Drops::default().read(&log, FAST), Away::No);
        std::fs::write(&log, "Checkmate!\nDFU mode device disconnected\n").unwrap();
        assert_eq!(dropped(&log, 0, FAST), Some(FAST.settle));
    }

    #[test]
    fn macos_locations_have_no_control() {
        assert_eq!(port_control("0x14100000", Path::new("/sys/bus/usb/devices")), None);
        assert_eq!(port_control("../x", Path::new("/sys/bus/usb/devices")), None);
    }
}
