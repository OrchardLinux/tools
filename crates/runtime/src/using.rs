//! Another program that has the device open (macOS): a browser, a flashing
//! tool, anything that took it when it showed up. While it has it, a start
//! can fail with "another program is using the device". Often it does no
//! harm, so nothing waits for it: the installers name it and offer to quit
//! it, and a start that fails on it names it in its error.

/// The first program a person can quit that has the device at `location`
/// open, with its process number. Never this orchard or a tool it started,
/// and never a part of the system (usbmuxd, the Finder's helpers): those
/// belong there and nobody can quit them. None on other systems.
pub fn program(location: &str) -> Option<(u32, String)> {
    orchard_usb::holders(location).into_iter().find(|(pid, _)| {
        let (path, parents) = process(*pid);
        // A process that is gone since the registry was read has no file.
        !path.is_empty() && counts(&path, &parents, std::process::id())
    })
}

/// Whether a holder is somebody's program: not part of the system (by where
/// its file is) and not started by this orchard (`own` among its parents).
fn counts(path: &str, parents: &[u32], own: u32) -> bool {
    const SYSTEM: &[&str] = &["/System/", "/usr/libexec/", "/usr/sbin/", "/usr/bin/", "/sbin/", "/bin/", "/Library/Apple/"];
    !parents.contains(&own) && !SYSTEM.iter().any(|s| path.starts_with(s))
}

/// A process's file and its parents, nearest first (`ps`); empty for one
/// that is gone.
fn process(pid: u32) -> (String, Vec<u32>) {
    let ask = |pid: u32, what: &str| {
        let out = std::process::Command::new("/bin/ps").args(["-o", what, "-p", &pid.to_string()]).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|s| !s.is_empty())
    };
    let path = ask(pid, "comm=").unwrap_or_default();
    let mut parents = Vec::new();
    let mut at = pid;
    while let Some(parent) = ask(at, "ppid=").and_then(|p| p.parse::<u32>().ok()).filter(|p| *p > 1 && parents.len() < 8) {
        parents.push(parent);
        at = parent;
    }
    (path, parents)
}

/// Asks the program to quit, as its own Quit would (SIGTERM).
pub fn quit(pid: u32, name: &str) {
    crate::bench::quit_program(pid, name);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_somebodys_own_program_counts() {
        // A browser: counts.
        assert!(counts("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser", &[1234], 77));
        // The system's own: usbmuxd, the Finder's device helper.
        assert!(!counts("/System/Library/PrivateFrameworks/MobileDevice.framework/Versions/A/Resources/usbmuxd", &[], 77));
        assert!(!counts("/usr/libexec/AMPDevicesAgent", &[], 77));
        // A tool this orchard started, also through sudo.
        assert!(!counts("/Users/x/.cache/orchard/tools/palera1n", &[900, 77], 77));
        // A palera1n somebody else started.
        assert!(counts("/usr/local/bin/palera1n", &[900], 77));
    }
}
