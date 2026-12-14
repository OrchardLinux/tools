//! Another program that has the device open (macOS): a browser, a flashing
//! tool, anything that took it when it showed up. While it has it, a start
//! fails with "another program is using the device"; the installers name it
//! and offer to quit it, and a start from DFU mode waits until it let go.
use std::time::Duration;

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

/// How long a start waits for such a program to let go. Not for good: the
/// screens offer to start over after a while, and a start that still waited
/// then would run next to the new one once the program quits.
pub const WAIT: Duration = Duration::from_secs(120);

/// Waits until no such program has the device at `location`, for at most
/// [`WAIT`]: before a start from DFU mode, which it would break. The screens
/// show who it is from the driver's own look (`Event::UsedBy`), with the way
/// to quit it. Whether it waited at all: the device may have changed since.
pub fn wait_free(location: &str) -> orchard_cache::Result<bool> {
    wait_free_with(|| program(location), WAIT, Duration::from_millis(500))
}

fn wait_free_with(mut look: impl FnMut() -> Option<(u32, String)>, most: Duration, every: Duration) -> orchard_cache::Result<bool> {
    let started = std::time::Instant::now();
    let mut said = None;
    while let Some((pid, name)) = look() {
        if said != Some(pid) {
            said = Some(pid);
            orchard_cache::runlog::line("wait", &format!("{name} (pid {pid}) has the device open: waiting until it lets go"));
        }
        if started.elapsed() >= most {
            return Err(orchard_cache::Error::new(orchard_cache::Code::Usb, format!("another program is using the device; open in {name} (pid {pid})"))
                .hint(format!("Quit {name} and start again.")));
        }
        std::thread::sleep(every);
    }
    if said.is_some() {
        orchard_cache::runlog::line("wait", "the device is free");
    }
    Ok(said.is_some())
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

    #[test]
    fn a_start_waits_for_the_program_but_not_for_good() {
        let none = Duration::ZERO;
        // Nothing has it: no wait.
        assert_eq!(wait_free_with(|| None, none, none).unwrap(), false);
        // It lets go on the third look.
        let mut looks = 0;
        let waited = wait_free_with(
            || {
                looks += 1;
                (looks < 3).then(|| (4683, "Brave Browser".to_owned()))
            },
            Duration::from_secs(60),
            none,
        );
        assert_eq!((waited.unwrap(), looks), (true, 3));
        // It never does: the error names it.
        let error = wait_free_with(|| Some((4683, "Brave Browser".to_owned())), none, none).unwrap_err();
        assert!(error.message.contains("open in Brave Browser (pid 4683)"), "{}", error.message);
    }
}
