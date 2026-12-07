//! Tools of ours left running by an earlier run. A checkra1n or palera1n
//! whose run is gone keeps taking every Apple device that shows up in DFU
//! mode and knocks it off USB within a second or two, so no start can work
//! while it runs. Earlier versions left them behind when the window was
//! closed or the tool was stopped (Linux, through `script`); a crash can
//! still on macOS.
//!
//! Only our own copies count (executables in the cache's `tools/`), and
//! only those without a living run: a tool's parent is the orchard that
//! started it, or `script` under it; a tool whose parent (or its `script`'s
//! parent) is gone was taken over by the system (`launchd`, init, or
//! `systemd --user`). A tool that another orchard on the same computer is
//! running for another device is left alone.
use std::path::{Path, PathBuf};

/// A process, as far as this needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Process {
    pub pid: i32,
    pub ppid: i32,
    /// Its executable, as the system tells it (on Linux the program's file,
    /// on macOS the path it was started with).
    pub exe: PathBuf,
}

/// Stops our tools in `tools` whose run is gone; returns one line for the
/// run log about each.
pub(crate) fn stop(tools: &Path) -> Vec<String> {
    let processes = list();
    // The system names a program by its real path.
    let real = std::fs::canonicalize(tools).unwrap_or_else(|_| tools.to_owned());
    let mut found = strays(&processes, tools);
    for p in strays(&processes, &real) {
        if !found.contains(&p) {
            found.push(p);
        }
    }
    found
        .into_iter()
        .map(|stray| {
            // SAFETY: a signal to a process of this account.
            let killed = unsafe { libc::kill(stray.pid, libc::SIGKILL) } == 0;
            let name = stray.exe.file_name().map_or_else(|| stray.exe.display().to_string(), |n| n.to_string_lossy().into_owned());
            match killed {
                true => format!("stopped {name} (process {}), left running by an earlier run: it takes every device in DFU mode", stray.pid),
                false => format!("could not stop {name} (process {}), left running by an earlier run: {}", stray.pid, std::io::Error::last_os_error()),
            }
        })
        .collect()
}

/// The processes to stop: our tools without a run, and a `script` that
/// holds one of them.
pub(crate) fn strays<'a>(processes: &'a [Process], tools: &Path) -> Vec<&'a Process> {
    let by_pid = |pid: i32| processes.iter().find(|p| p.pid == pid);
    let named = |p: &Process, name: &str| p.exe.file_name().is_some_and(|n| n == name);
    // Taken over by the system: the parent is gone.
    let adopter = |pid: i32| match by_pid(pid) {
        None => true,
        Some(p) => p.pid == 1 || named(p, "systemd") || named(p, "launchd") || named(p, "init"),
    };
    let mut out = Vec::new();
    for tool in processes.iter().filter(|p| p.exe.starts_with(tools)) {
        let parent = by_pid(tool.ppid);
        match parent {
            Some(script) if named(script, "script") => {
                if adopter(script.ppid) {
                    out.push(tool);
                    out.push(script);
                }
            }
            _ if adopter(tool.ppid) => out.push(tool),
            _ => {}
        }
    }
    out
}

/// This account's processes. Others' are not readable, nor needed.
#[cfg(target_os = "linux")]
fn list() -> Vec<Process> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.filter_map(|entry| {
        let entry = entry.ok()?;
        let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        let exe = std::fs::read_link(entry.path().join("exe")).ok()?;
        // A replaced file reads "… (deleted)".
        let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
        Some(Process { pid, ppid: ppid_from_stat(&stat)?, exe })
    })
    .collect()
}

/// The parent from /proc/PID/stat: "PID (NAME) STATE PPID …"; the name
/// may hold spaces and parentheses, so it is read after the last ')'.
#[cfg(any(target_os = "linux", test))]
fn ppid_from_stat(stat: &str) -> Option<i32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "macos")]
fn list() -> Vec<Process> {
    let uid = unsafe { libc::getuid() }.to_string();
    let Ok(out) = std::process::Command::new("/bin/ps").args(["-U", &uid, "-o", "pid=,ppid=,comm="]).output() else { return Vec::new() };
    parse_ps(&String::from_utf8_lossy(&out.stdout))
}

/// `ps -o pid=,ppid=,comm=` lines; the path may hold spaces.
#[cfg(any(target_os = "macos", test))]
fn parse_ps(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut number = || -> Option<i32> {
                let (n, after) = rest.split_once(char::is_whitespace)?;
                rest = after.trim_start();
                n.parse().ok()
            };
            let (pid, ppid) = (number()?, number()?);
            Some(Process { pid, ppid, exe: PathBuf::from(rest.trim_end()) })
        })
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn list() -> Vec<Process> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOLS: &str = "/home/u/.cache/orchard/tools";

    fn p(pid: i32, ppid: i32, exe: &str) -> Process {
        Process { pid, ppid, exe: PathBuf::from(exe) }
    }

    fn pids(found: Vec<&Process>) -> Vec<i32> {
        found.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn a_checkra1n_under_a_script_whose_orchard_quit_is_stopped_with_it() {
        // The Fedora report: the window was closed, `script` and checkra1n
        // went on under systemd --user.
        let list = [
            p(1, 0, "/usr/lib/systemd/systemd"),
            p(1277, 1, "/usr/lib/systemd/systemd"),
            p(4950, 1277, "/usr/bin/script"),
            p(4962, 4950, "/home/u/.cache/orchard/tools/checkra1n-dac99a7b1c2d3e4f"),
        ];
        assert_eq!(pids(strays(&list, Path::new(TOOLS))), [4962, 4950]);
    }

    #[test]
    fn a_tool_whose_script_was_stopped_is_stopped() {
        let list = [p(1, 0, "/sbin/init"), p(4962, 1, "/home/u/.cache/orchard/tools/checkra1n-dac99a7b1c2d3e4f")];
        assert_eq!(pids(strays(&list, Path::new(TOOLS))), [4962]);
    }

    #[test]
    fn a_tool_whose_parent_is_gone_from_the_list_is_stopped() {
        let list = [p(4962, 4000, "/home/u/.cache/orchard/tools/palera1n-eb636e0011223344")];
        assert_eq!(pids(strays(&list, Path::new(TOOLS))), [4962]);
    }

    #[test]
    fn a_tool_another_orchard_runs_now_is_left_alone() {
        let list = [
            p(1, 0, "/sbin/launchd"),
            // Directly under orchard (this version) …
            p(500, 1, "/Applications/Install Omarchy A.app/Contents/MacOS/install-omarchy-a"),
            p(501, 500, "/home/u/.cache/orchard/tools/palera1n-eb636e0011223344"),
            // … and under `script` under an older orchard.
            p(600, 1, "/usr/local/bin/orchard"),
            p(601, 600, "/usr/bin/script"),
            p(602, 601, "/home/u/.cache/orchard/tools/checkra1n-dac99a7b1c2d3e4f"),
        ];
        assert!(strays(&list, Path::new(TOOLS)).is_empty());
    }

    #[test]
    fn other_programs_are_never_touched() {
        // The user's own checkra1n, and programs that lost their parent.
        let list = [p(1, 0, "/sbin/init"), p(700, 1, "/usr/local/bin/checkra1n"), p(701, 1, "/usr/bin/script"), p(702, 701, "/usr/bin/bash")];
        assert!(strays(&list, Path::new(TOOLS)).is_empty());
    }

    #[test]
    fn the_parent_is_read_after_the_name() {
        assert_eq!(ppid_from_stat("4962 (checkra1n-dac99) S 4950 4962 4962 0 -1"), Some(4950));
        assert_eq!(ppid_from_stat("7 (a) b (c)) R 3 7 7"), Some(3));
    }

    #[test]
    fn ps_lines_keep_spaces_in_the_path() {
        let text = "    1     0 /sbin/launchd\n  501   500 /Users/u/Library/Caches/My Cache/tools/palera1n-x\n";
        assert_eq!(parse_ps(text), [p(1, 0, "/sbin/launchd"), p(501, 500, "/Users/u/Library/Caches/My Cache/tools/palera1n-x")]);
    }
}
