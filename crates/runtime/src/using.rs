//! Another program that has the device open (macOS and Linux): a browser, a flashing
//! tool, anything that took it when it showed up. While it has it, a start
//! can fail with "another program is using the device". Often it does no
//! harm, so nothing waits for it: the installers name it and offer to quit
//! it, and a start that fails on it names it in its error.

/// The first program a person can quit that has the device at `location`
/// open, with its process number. Never this orchard or a tool it started,
/// and never a part of the system (usbmuxd, the Finder's helpers): those
/// belong there and nobody can quit them. On Linux only programs of this
/// account are seen (and every program when orchard runs as root).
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
    !parents.contains(&own) && !system(path, cfg!(target_os = "linux"))
}

/// Whether the program at `path` is a part of the system nobody quits. On
/// macOS everything Apple installs; on Linux, where people's own programs
/// sit in /usr/bin too, the USB device daemons by name.
fn system(path: &str, linux: bool) -> bool {
    if linux {
        const DAEMONS: &[&str] = &["usbmuxd", "systemd-udevd", "udevadm"];
        let name = path.rsplit('/').next().unwrap_or(path);
        return DAEMONS.contains(&name);
    }
    const SYSTEM: &[&str] = &["/System/", "/usr/libexec/", "/usr/sbin/", "/usr/bin/", "/sbin/", "/bin/", "/Library/Apple/"];
    SYSTEM.iter().any(|s| path.starts_with(s))
}

/// A process's file and its parents, nearest first; empty for one that is
/// gone. Linux reads /proc (its `ps` names no file), macOS asks `ps`.
fn process(pid: u32) -> (String, Vec<u32>) {
    if cfg!(target_os = "linux") {
        let ppid = |pid: u32| -> Option<u32> {
            // "PID (comm) STATE PPID ...": comm may hold spaces and parentheses.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
        };
        let path = std::fs::read_link(format!("/proc/{pid}/exe"))
            .map(|p| p.display().to_string())
            .or_else(|_| std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|c| c.trim().to_owned()))
            .unwrap_or_default();
        let mut parents = Vec::new();
        let mut at = pid;
        while let Some(parent) = ppid(at).filter(|p| *p > 1 && parents.len() < 8) {
            parents.push(parent);
            at = parent;
        }
        return (path, parents);
    }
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
        // macOS: a browser counts; usbmuxd and the Finder's device helper don't.
        assert!(!system("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser", false));
        assert!(system("/System/Library/PrivateFrameworks/MobileDevice.framework/Versions/A/Resources/usbmuxd", false));
        assert!(system("/usr/libexec/AMPDevicesAgent", false));
        // Linux: people's programs live in /usr/bin as well; the daemons don't count.
        assert!(!system("/usr/bin/firefox", true));
        assert!(!system("/usr/lib/fwupd/fwupd", true));
        assert!(system("/usr/sbin/usbmuxd", true));
        // A tool this orchard started, also through sudo; one somebody else started.
        assert!(!counts("/Users/x/.cache/orchard/tools/palera1n", &[900, 77], 77));
        assert!(counts("/opt/palera1n/palera1n", &[900], 77));
    }
}
