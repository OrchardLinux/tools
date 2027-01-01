//! A panic's message, place and stack, written to Orchard's log before the
//! process ends. Release builds abort on a panic and carry no symbols:
//! stderr goes into the run log through a pipe whose reader thread is gone
//! with the abort, so a crash left at most the panic's first line (tools
//! 0.4.3's "panicked at crates/app/src/install_screens.rs:919:44:" and
//! nothing after). The hook writes straight to the file instead: the run
//! log where one is started, else `~/Library/Logs/Orchard/orchard.log`
//! (macOS) or `$XDG_STATE_HOME/orchard/orchard.log` (elsewhere). The stack
//! is also given as each frame's image and offset in it, which the build's
//! symbols turn into functions (`atos -o orchard -l 0 OFFSET`) where the
//! binary itself has none.
use std::io::Write;
use std::path::PathBuf;

/// Installs the hook, ahead of the one in place (which still prints to stderr).
pub fn install() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write(&report(info));
        // Nobody reads what is printed any more: the terminal was closed.
        // That is no crash to report, and going on unseen would hold the
        // next device: it ends here as a closed terminal ends a program.
        if nobody_reads(&message(info)) {
            end(HUNG_UP);
        }
        previous(info);
    }));
}

/// The exit status of a program its closed terminal ended (128 + SIGHUP).
const HUNG_UP: i32 = 129;

/// Whether a panic's message is `println!`'s or `eprintln!`'s for an output
/// that is gone: a closed terminal (EIO) or a closed pipe (EPIPE).
fn nobody_reads(message: &str) -> bool {
    message.starts_with("failed printing to ") && [5, 32].iter().any(|code| message.ends_with(&format!("(os error {code})")))
}

/// Ends the process at once, as an abort does: nothing of it runs on.
fn end(status: i32) -> ! {
    #[cfg(unix)]
    // SAFETY: _exit only ends the process.
    unsafe {
        libc::_exit(status)
    }
    #[cfg(not(unix))]
    std::process::exit(status)
}

fn message(info: &std::panic::PanicHookInfo<'_>) -> String {
    info.payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_owned())
}

/// What a panic says: thread, place, message, then the stack.
pub fn report(info: &std::panic::PanicHookInfo<'_>) -> String {
    let message = message(info);
    let place = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "an unknown place".into());
    let thread = std::thread::current();
    let mut out = format!("thread '{}' panicked at {place}:\n{message}\n", thread.name().unwrap_or("unnamed"));
    out.push_str(&format!("backtrace:\n{}\n", std::backtrace::Backtrace::force_capture()));
    let frames = frames();
    if !frames.is_empty() {
        out.push_str("frames (image + offset):\n");
        out.push_str(&frames);
    }
    out
}

/// Into the run log, else into the file of its own.
fn write(text: &str) {
    if crate::runlog::line_urgent("panic", text) {
        return;
    }
    let Some(path) = fallback_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{}\n{text}", crate::runlog::date_time());
    }
}

/// Where a panic goes without a run log.
pub fn fallback_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library/Logs/Orchard/orchard.log"));
    }
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home.map(|h| h.join(".local/state")));
    state.map(|s| s.join("orchard/orchard.log"))
}

/// Each frame of the calling thread's stack as `image + 0xOFFSET` (the
/// offset from the image's load address, as macOS crash reports give it).
#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
fn frames() -> String {
    let mut ips = [std::ptr::null_mut::<libc::c_void>(); 64];
    // SAFETY: backtrace() fills at most the given count of slots; dladdr()
    // reads an address and fills the zeroed Dl_info it is given.
    let count = unsafe { libc::backtrace(ips.as_mut_ptr(), ips.len() as libc::c_int) }.max(0) as usize;
    let mut out = String::new();
    for &ip in &ips[..count] {
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::dladdr(ip as *const libc::c_void, &mut info) } != 0;
        if found && !info.dli_fbase.is_null() {
            let image = if info.dli_fname.is_null() {
                "?".to_owned()
            } else {
                let path = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy().into_owned();
                path.rsplit('/').next().unwrap_or(&path).to_owned()
            };
            out.push_str(&format!("  {image} + 0x{:x}\n", (ip as usize).wrapping_sub(info.dli_fbase as usize)));
        } else {
            out.push_str(&format!("  0x{:x}\n", ip as usize));
        }
    }
    out
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
fn frames() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In a child process (the hook and the log are the process's own): a
    /// panic's place, message and stack reach the run log, written at once
    /// (not through stderr, whose reader an abort cuts off).
    #[test]
    fn a_panic_is_written_to_the_run_log_with_its_place_message_and_stack() {
        if let Some(path) = std::env::var_os("ORCHARD_PANIC_CHILD") {
            crate::runlog::start_at(std::path::Path::new(&path), "test").expect("started");
            install();
            let drawing = std::thread::Builder::new().name("drawing".into()).spawn(|| {
                let inputs: Option<u8> = None;
                inputs.expect("account inputs");
            });
            assert!(drawing.unwrap().join().is_err());
            return;
        }
        let path = std::env::temp_dir().join(format!("orchard-panic-{}.log", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "panic_log::tests::a_panic_is_written_to_the_run_log_with_its_place_message_and_stack", "--nocapture", "--test-threads=1"])
            .env("ORCHARD_PANIC_CHILD", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("[panic] thread 'drawing' panicked at crates/cache/src/panic_log.rs:"), "{text}");
        assert!(text.contains("[panic] account inputs"), "{text}");
        assert!(text.contains("[panic] backtrace:"), "{text}");
        if cfg!(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))) {
            assert!(text.contains("[panic] frames (image + offset):") && text.contains(" + 0x"), "{text}");
        }
    }

    /// In a child process whose terminal is gone: a line for it ends the
    /// program as a closed terminal does, with no crash.
    #[cfg(unix)]
    #[test]
    fn a_line_for_a_closed_terminal_ends_the_program_without_a_crash() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        if let Some(path) = std::env::var_os("ORCHARD_HUNG_UP_CHILD") {
            crate::runlog::start_at(std::path::Path::new(&path), "test").expect("started");
            install();
            eprintln!("Connect your iPhone or iPad by USB");
            return;
        }
        let run = |stderr: std::process::Stdio| {
            let path = std::env::temp_dir().join(format!("orchard-hung-up-{}.log", std::process::id()));
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "panic_log::tests::a_line_for_a_closed_terminal_ends_the_program_without_a_crash", "--nocapture", "--test-threads=1"])
                .env("ORCHARD_HUNG_UP_CHILD", &path)
                .stderr(stderr)
                .output()
                .unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            (out.status.code(), text)
        };
        let (mut terminal, mut its) = (0, 0);
        // SAFETY: a new pty; both ends are owned right after.
        let (terminal, its) = unsafe {
            assert_eq!(libc::openpty(&mut terminal, &mut its, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            // Not for the child of a test beside this one.
            libc::fcntl(terminal, libc::F_SETFD, libc::FD_CLOEXEC);
            (OwnedFd::from_raw_fd(terminal), OwnedFd::from_raw_fd(its))
        };
        drop(terminal);
        // Gone once such a child, just forked, has let go of it as well.
        let since = std::time::Instant::now();
        let gone = || {
            let mut at = libc::pollfd { fd: its.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
            // SAFETY: one pollfd, and no wait.
            unsafe { libc::poll(&mut at, 1, 0) };
            at.revents & libc::POLLHUP != 0
        };
        while !gone() {
            assert!(since.elapsed() < std::time::Duration::from_secs(10), "the terminal stays open");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (status, text) = run(its.into());
        assert_eq!(status, Some(HUNG_UP), "{text}");
        assert!(text.contains("failed printing to stderr"), "{text}");
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        assert_eq!(run(writer.into()).0, Some(HUNG_UP));
    }

    #[test]
    fn without_a_run_log_a_panic_goes_to_the_platforms_log_place() {
        let path = fallback_path().unwrap();
        if cfg!(target_os = "macos") {
            assert!(path.ends_with("Library/Logs/Orchard/orchard.log"), "{}", path.display());
        } else {
            assert!(path.ends_with("orchard/orchard.log"), "{}", path.display());
        }
    }
}
