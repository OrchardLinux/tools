//! The run log: one file per run with everything that happened in order,
//! orchard's own steps and the output of the tools it ran.
//!
//! ```text
//! [000.0] [orchard] Run log, 2026-11-28 11:48:12, orchard 0.2.0
//! [011.2] [palera1n 2.4]  - [11/28/26 11:48:24] <Info>: Checkmate!
//! [021.4] [orchard] USB port reset 1: … off and on again, 10.0 s after the device dropped
//! ```
//!
//! Each line has the seconds since the run started and who said it. A line is
//! written to the file the moment it is said, at the file's end, so a run
//! that is cancelled or killed leaves its log up to there. An ECID is never
//! written, nor a secret ([`secret`]: an Apple ID, a password, a code, a
//! PIN): the log can be posted as it is.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Log {
    file: Mutex<std::fs::File>,
    started: Instant,
    /// Where the file is now: [`device`] renames it once.
    path: Mutex<&'static Path>,
}

static LOG: OnceLock<Log> = OnceLock::new();
/// Values never written (the device's ECID, in the spellings tools print).
static HIDDEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Secrets never written, in every spelling [`secret`] knows, longest first.
static SECRETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Starts this process's run log at `path` (added to, where it exists), with
/// `title` in its first line. Once per process: a second start keeps the
/// first. None where the file cannot be written.
pub fn start_at(path: &Path, title: &str) -> Option<&'static Path> {
    if LOG.get().is_none() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok()?;
        }
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        if LOG.set(Log { file: Mutex::new(file), started: Instant::now(), path: Mutex::new(Box::leak(path.to_owned().into_boxed_path())) }).is_ok() {
            line("orchard", &format!("Run log, {}, {title}", date_time()));
        }
    }
    self::path()
}

/// Starts the run log as `logs/DATE-TIME-NAME.log` in the default cache.
pub fn start(name: &str, title: &str) -> Option<&'static Path> {
    if let Some(path) = path() {
        return Some(path);
    }
    start_at(&default_path(name)?, title)
}

/// Where a run log started now goes without a path of its own:
/// `logs/DATE-TIME-NAME.log` in the default cache, so the logs sort by time.
pub fn default_path(name: &str) -> Option<PathBuf> {
    let dir = crate::store::default_dir().ok()?.join("logs");
    let stamp: String = date_time().chars().filter(|c| *c != ':').map(|c| if c == ' ' { '-' } else { c }).collect();
    Some(dir.join(format!("{stamp}-{name}.log")))
}

/// The run log's file, once started.
pub fn path() -> Option<&'static Path> {
    LOG.get().and_then(|l| l.path.lock().ok().map(|p| *p))
}

/// Names the device this run works on, once per process: `what` (its
/// board, mode and USB port) as a line of the log, and `board` in the
/// file's name (`DATE-TIME-NAME-BOARD.log`), so that the logs of runs on
/// several devices at once can be told apart without opening them. Only a
/// log in the default folder is renamed: a file someone named stays theirs.
/// Never the ECID: the name is pasted where the log is.
pub fn device(board: &str, what: &str) {
    static NAMED: std::sync::Once = std::sync::Once::new();
    let Some(log) = LOG.get() else { return };
    NAMED.call_once(|| {
        line("orchard", &format!("Device: {what}"));
        let Ok(mut path) = log.path.lock() else { return };
        if let Some(renamed) = with_board(*path, board) {
            if std::fs::rename(*path, &renamed).is_ok() {
                *path = Box::leak(renamed.into_boxed_path());
            }
        }
    });
}

/// `logs/DATE-TIME-NAME.log` of the default cache as
/// `logs/DATE-TIME-NAME-BOARD.log`; None for any other file, and for a
/// board that is not a plain name.
fn with_board(path: &Path, board: &str) -> Option<PathBuf> {
    let logs = crate::store::default_dir().ok()?.join("logs");
    let plain = !board.is_empty() && board.len() <= 24 && board.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let stem = path.file_stem()?.to_str()?;
    (plain && path.parent()? == logs && path.extension()? == "log").then(|| logs.join(format!("{stem}-{board}.log")))
}

/// As [`line`], for what the caller also prints to stderr: written only
/// while stderr is not captured into the log, where it would be there twice.
pub fn shown(source: &str, text: &str) {
    if CAPTURED.lock().is_ok_and(|captured| captured.is_none()) {
        line(source, text);
    }
}

/// Never writes `value` (an ECID) from here on, in any hex spelling.
pub fn hide(value: &str) {
    let digits = value.trim().trim_start_matches("0x").trim_start_matches("0X").trim_start_matches('0').to_ascii_lowercase();
    if digits.len() < 6 {
        return;
    }
    if let Ok(mut hidden) = HIDDEN.lock() {
        if !hidden.contains(&digits) {
            hidden.push(digits);
        }
    }
}

/// Never writes `value` from here on: an Apple ID, a password, a code or
/// a PIN, the moment it is known. Every spelling a tool or a formatter
/// gives it is hidden: as it is, trimmed, escaped as Rust's `{:?}` and JSON
/// write it, and percent-encoded; letters in any case. Values shorter than
/// four characters are no secret anything could be told from.
pub fn secret(value: &str) {
    let mut forms = Vec::new();
    for value in [value, value.trim()] {
        let debug = format!("{value:?}");
        let json = serde_json::to_string(value).unwrap_or_default();
        for form in [value.to_owned(), debug[1..debug.len() - 1].to_owned(), json.get(1..json.len().saturating_sub(1)).unwrap_or("").to_owned(), percent_encoded(value)] {
            let form = form.to_ascii_lowercase();
            if form.chars().count() >= 4 && !forms.contains(&form) {
                forms.push(form);
            }
        }
    }
    if let Ok(mut secrets) = SECRETS.lock() {
        for form in forms {
            if !secrets.contains(&form) {
                secrets.push(form);
            }
        }
        // Longest first: a form inside a longer one leaves none of it behind.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    }
}

/// `value` as a URL's query writes it: every byte but A-Z, a-z, 0-9 and
/// `-._~` as %XX.
fn percent_encoded(value: &str) -> String {
    value.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// `text` as the log writes it: without the secrets and the ECIDs. For a
/// file of a tool's own output, kept next to the log.
pub fn clean(text: &str) -> String {
    cleaned(text)
}

/// Every place `value` (lower case) stands in `text`, in any case, as
/// "(hidden)".
fn replace_any_case(out: &mut String, value: &str) {
    if value.is_empty() {
        return;
    }
    let mut from = 0;
    while let Some(at) = out[from..].to_ascii_lowercase().find(value).map(|i| from + i) {
        out.replace_range(at..at + value.len(), "(hidden)");
        from = at + "(hidden)".len();
    }
}

/// `text` as it is written: without the secrets, the hidden values, and the
/// hex number behind any "ECID".
fn cleaned(text: &str) -> String {
    let mut out = text.to_owned();
    if let Ok(secrets) = SECRETS.lock() {
        for value in secrets.iter() {
            replace_any_case(&mut out, value);
        }
    }
    if let Ok(hidden) = HIDDEN.lock() {
        for value in hidden.iter() {
            while let Some(at) = out.to_ascii_lowercase().find(value.as_str()) {
                out.replace_range(at..at + value.len(), "(hidden)");
            }
        }
    }
    let mut from = 0;
    while let Some(found) = out[from..].to_ascii_lowercase().find("ecid") {
        let label_end = from + found + 4;
        let rest = &out[label_end..];
        let skip = rest.len() - rest.trim_start_matches([':', '=', ' ', '\t']).len();
        let number = &rest[skip..];
        let prefix = if number.starts_with("0x") || number.starts_with("0X") { 2 } else { 0 };
        let digits = number[prefix..].chars().take_while(char::is_ascii_hexdigit).count();
        if digits >= 6 && skip <= 3 {
            let (start, end) = (label_end + skip, label_end + skip + prefix + digits);
            out.replace_range(start..end, "(hidden)");
            from = start + "(hidden)".len();
        } else {
            from = label_end;
        }
    }
    out
}

/// Adds what `source` said, each line of `text` as a line of its own. Does
/// nothing before the log is started.
pub fn line(source: &str, text: &str) {
    let Some(log) = LOG.get() else { return };
    let seconds = log.started.elapsed().as_secs_f64();
    let mut entry = String::new();
    for part in cleaned(text).split(['\n', '\r']).map(str::trim_end).filter(|l| !l.trim().is_empty()) {
        entry.push_str(&format!("[{seconds:05.1}] [{source}] {part}\n"));
    }
    if entry.is_empty() {
        return;
    }
    // One write per entry, at the file's end: nothing is held back.
    if let Ok(mut file) = log.file.lock() {
        let _ = file.write_all(entry.as_bytes());
    }
}

/// A line for the run log alone, formatted as `println!` does: what
/// happened inside, for a report. Never on the terminal, which says only
/// what the person needs; a command with no run log drops it.
#[macro_export]
macro_rules! note {
    ($($said:tt)*) => {
        $crate::runlog::line("orchard", &format!($($said)*))
    };
}

/// As [`line`], for a panic about to abort the process: never waits on the
/// log's lock for long (the panic may have struck while this thread held
/// it). False where the log isn't started or couldn't be written to.
pub fn line_urgent(source: &str, text: &str) -> bool {
    let Some(log) = LOG.get() else { return false };
    let seconds = log.started.elapsed().as_secs_f64();
    let mut entry = String::new();
    for part in cleaned(text).split(['\n', '\r']).map(str::trim_end).filter(|l| !l.trim().is_empty()) {
        entry.push_str(&format!("[{seconds:05.1}] [{source}] {part}\n"));
    }
    for _ in 0..20 {
        match log.file.try_lock() {
            Ok(mut file) => return file.write_all(entry.as_bytes()).and_then(|()| file.flush()).is_ok(),
            Err(std::sync::TryLockError::Poisoned(p)) => return p.into_inner().write_all(entry.as_bytes()).is_ok(),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    false
}

/// The log file's descriptor, for a signal handler that may only write():
/// None before the log is started.
pub fn raw_fd() -> Option<std::os::fd::RawFd> {
    use std::os::fd::AsRawFd;
    let log = LOG.get()?;
    // The lock is never held across a call out: try it, else it is a write
    // under way, whose descriptor is the same.
    let fd = match log.file.try_lock() {
        Ok(file) => file.as_raw_fd(),
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().as_raw_fd(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    Some(fd)
}

/// The log's last `n` lines.
pub fn tail(n: usize) -> Vec<String> {
    let Some(text) = path().and_then(|p| std::fs::read(p).ok()) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

/// What `stderr` was before the log took it, and whether the reader is done.
struct Captured {
    terminal: libc::c_int,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

static CAPTURED: Mutex<Option<Captured>> = Mutex::new(None);

/// Sends everything this process writes to stderr into the run log, as
/// orchard's own lines, and with `echo` also on to where stderr went before.
/// False where that isn't possible (stderr stays as it is).
pub fn capture_stderr(echo: bool) -> bool {
    use std::io::{BufRead, BufReader};
    use std::os::fd::FromRawFd;
    let Ok(mut captured) = CAPTURED.lock() else { return false };
    if captured.is_some() {
        return true;
    }
    if LOG.get().is_none() {
        return false;
    }
    // SAFETY: a new pipe; fd 2 is duplicated aside, then replaced by the
    // pipe's write end. The reader thread owns the read end.
    let (read, terminal) = unsafe {
        let mut fds = [0; 2];
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return false;
        }
        let terminal = libc::dup(2);
        if terminal < 0 || libc::dup2(fds[1], 2) < 0 {
            libc::close(fds[0]);
            libc::close(fds[1]);
            return false;
        }
        libc::close(fds[1]);
        (std::fs::File::from_raw_fd(fds[0]), terminal)
    };
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let finished = done.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(read);
        let mut bytes = Vec::new();
        while reader.read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {
            if echo {
                // SAFETY: `terminal` stays open for the process's life.
                unsafe {
                    libc::write(terminal, bytes.as_ptr().cast(), bytes.len());
                }
            }
            line("orchard", &String::from_utf8_lossy(&bytes));
            bytes.clear();
        }
        finished.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    *captured = Some(Captured { terminal, done });
    true
}

/// Where stderr went before the log took it, for a child that must write
/// to the person's terminal and never into the log (a sign-in that asks
/// for a password). None while stderr is not captured: it is that already.
pub fn terminal_stderr() -> Option<std::process::Stdio> {
    use std::os::fd::FromRawFd;
    let captured = CAPTURED.lock().ok()?;
    let terminal = captured.as_ref()?.terminal;
    // SAFETY: a new descriptor of our own, the copy of one that stays open.
    let fd = unsafe { libc::dup(terminal) };
    (fd >= 0).then(|| unsafe { std::process::Stdio::from(std::os::fd::OwnedFd::from_raw_fd(fd)) })
}

/// Gives stderr back and waits (briefly) until what was written to it has
/// reached the log and the terminal: before the process ends.
pub fn release_stderr() {
    let Some(captured) = CAPTURED.lock().ok().and_then(|mut c| c.take()) else { return };
    // SAFETY: puts the earlier stderr back on fd 2, which closes the pipe's
    // write end, so the reader sees its end.
    unsafe {
        libc::dup2(captured.terminal, 2);
    }
    let until = Instant::now() + std::time::Duration::from_millis(500);
    while !captured.done.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// YYYY-MM-DD HH:MM:SS, local time.
pub(crate) fn date_time() -> String {
    // SAFETY: localtime_r fills the struct it is given.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return String::new();
        }
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_default_log_takes_the_board_into_its_name_and_no_other_file_does() {
        let logs = crate::store::default_dir().unwrap().join("logs");
        assert_eq!(super::with_board(&logs.join("2026-12-21-142808-resize.log"), "d201"), Some(logs.join("2026-12-21-142808-resize-d201.log")));
        // A file someone named, a name that is no board's, something else than a log.
        assert_eq!(super::with_board(std::path::Path::new("/tmp/mine.log"), "d201"), None);
        assert_eq!(super::with_board(&logs.join("a.log"), "../x"), None);
        assert_eq!(super::with_board(&logs.join("a.log"), ""), None);
        assert_eq!(super::with_board(&logs.join("a.txt"), "d201"), None);
    }

    use super::*;

    #[test]
    fn a_log_is_named_by_when_it_started() {
        let name = default_path("run").unwrap().file_name().unwrap().to_string_lossy().into_owned();
        let (date, rest) = name.split_at(10);
        assert!(date.split('-').map(str::len).eq([4, 2, 2]), "{name}");
        assert!(rest.len() == "-114812-run.log".len() && rest.ends_with("-run.log") && rest[1..7].chars().all(|c| c.is_ascii_digit()), "{name}");
    }

    #[test]
    fn an_ecid_is_never_written() {
        hide("0x001A2B3C4D5E6F");
        assert_eq!(cleaned("device 1a2b3c4d5e6f at 3-3"), "device (hidden) at 3-3");
        assert_eq!(cleaned("found 0x1A2B3C4D5E6F"), "found 0x(hidden)");
        assert_eq!(cleaned("CPID:8015 ECID:00AABBCCDDEEFF11 IBFL:3C"), "CPID:8015 ECID:(hidden) IBFL:3C");
        assert_eq!(cleaned("ecid = 0xAABBCCDDEEFF11, ECID unknown"), "ecid = (hidden), ECID unknown");
    }

    #[test]
    fn a_secret_is_never_written_in_any_spelling() {
        secret("Some.One+ios@iCloud.com");
        secret("pa\"ss wörd&1");
        assert_eq!(cleaned("Logged in as some.one+ios@icloud.com."), "Logged in as (hidden).");
        assert_eq!(cleaned("SignIn { apple_id: \"Some.One+ios@iCloud.com\", password: \"pa\\\"ss wörd&1\" }"), "SignIn { apple_id: \"(hidden)\", password: \"(hidden)\" }");
        assert_eq!(cleaned("{\"password\":\"pa\\\"ss wörd&1\"}"), "{\"password\":\"(hidden)\"}");
        assert_eq!(cleaned("?u=Some.One%2Bios%40iCloud.com&p=pa%22ss%20w%C3%B6rd%261"), "?u=(hidden)&p=(hidden)");
        assert_eq!(cleaned("SOME.ONE+IOS@ICLOUD.COM twice: some.one+ios@icloud.com"), "(hidden) twice: (hidden)");
        // Too short to be told from anything: the log stays readable.
        secret("ab");
        assert_eq!(cleaned("ab abc"), "ab abc");
    }

    /// In a child process: a secret registered once is in none of the log's
    /// lines, whether said, printed to stderr or formatted with `{:?}`.
    #[test]
    fn a_secret_reaches_the_file_through_no_door() {
        if let Some(path) = std::env::var_os("ORCHARD_RUNLOG_SECRET_CHILD") {
            let path = PathBuf::from(path);
            start_at(&path, "test").expect("started");
            secret("hunter2-secret");
            secret("person@example.com");
            #[derive(Debug)]
            #[allow(dead_code)]
            struct SignIn {
                apple_id: String,
                password: String,
            }
            line("orchard", &format!("{:?}", SignIn { apple_id: "person@example.com".into(), password: "hunter2-secret".into() }));
            assert!(capture_stderr(false));
            eprintln!("effect: SignIn {{ apple_id: \"person@example.com\", password: \"hunter2-secret\" }}");
            release_stderr();
            assert!(line_urgent("panic", "at hunter2-secret"));
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains("hunter2") && !text.contains("person@"), "{text}");
            assert_eq!(text.matches("(hidden)").count(), 5, "{text}");
            return;
        }
        let path = std::env::temp_dir().join(format!("orchard-runlog-secret-{}.log", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runlog::tests::a_secret_reaches_the_file_through_no_door", "--nocapture", "--test-threads=1"])
            .env("ORCHARD_RUNLOG_SECRET_CHILD", &path)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success(), "{}\n{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    }

    /// In a child process (the log and stderr are the process's own): lines
    /// are in the file at once, in order, each with its time and source, and
    /// stderr reaches both the file and the terminal.
    #[test]
    fn lines_are_in_the_file_as_soon_as_they_are_said() {
        if let Some(path) = std::env::var_os("ORCHARD_RUNLOG_CHILD") {
            let path = PathBuf::from(path);
            std::fs::write(&path, "an earlier run\n").unwrap();
            start_at(&path, "test").expect("started");
            line("palera1n 2.4", "\x20- Checkmate!\r\nsecond line\n");
            let now = std::fs::read_to_string(&path).unwrap();
            assert!(now.starts_with("an earlier run\n[000.0] [orchard] Run log, "), "added to: {now}");
            assert!(now.ends_with("] [palera1n 2.4]  - Checkmate!\n[000.0] [palera1n 2.4] second line\n"), "at once: {now}");
            assert!(capture_stderr(true));
            eprintln!("hello from orchard");
            release_stderr();
            assert!(std::fs::read_to_string(&path).unwrap().ends_with("] [orchard] hello from orchard\n"));
            return;
        }
        let path = std::env::temp_dir().join(format!("orchard-runlog-{}.log", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runlog::tests::lines_are_in_the_file_as_soon_as_they_are_said", "--nocapture", "--test-threads=1"])
            .env("ORCHARD_RUNLOG_CHILD", &path)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}\n{}", String::from_utf8_lossy(&out.stdout));
        assert!(stderr.contains("hello from orchard"), "and on the terminal: {stderr}");
        let _ = std::fs::remove_file(&path);
    }
}
