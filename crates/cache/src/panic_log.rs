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
        previous(info);
    }));
}

/// What a panic says: thread, place, message, then the stack.
pub fn report(info: &std::panic::PanicHookInfo<'_>) -> String {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_owned());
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
