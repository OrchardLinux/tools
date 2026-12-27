//! `doctor` and `setup`: what this computer has of what orchard uses from
//! it, each with what it is needed for, and getting one of them.
//!
//! orchard fetches its own tools when a run needs them, so this is only
//! about the computer: access to USB on Linux, and what a build runs.
//! `doctor` changes nothing; `setup NAME` does one thing and says what it
//! runs before it runs it.
use crate::args::Global;
use crate::output::{Output, Report};
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use serde::Serialize;
use std::fmt::Write;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::table::{self, Cell, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Ready,
    /// `setup NAME` gets it.
    Missing,
    /// Only the person can: `detail` says what.
    Yours,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    /// The name `setup` takes.
    pub name: &'static str,
    pub state: State,
    /// Which commands use it, and for what.
    pub needed_for: &'static str,
    /// What was found, or what is missing.
    pub detail: String,
    /// The command that gets it, when orchard can.
    pub setup: Option<String>,
}

#[derive(Serialize)]
pub struct Doctor {
    /// Whether nothing is missing.
    ready: bool,
    checks: Vec<Check>,
    /// What `setup` did, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    done: Vec<String>,
}

/// How a check reads in the table: its name, and what it is for.
fn words(name: &str) -> (&'static str, &'static str) {
    match name {
        "usb" => ("USB access", "devices"),
        "python" => ("Python", "building"),
        "git" => ("git", "building"),
        "podman" => ("Podman", "building"),
        "disk" => ("Free space", "building"),
        "ssh" => ("ssh-keygen", "SSH"),
        "usbmuxd" => ("usbmuxd", "devices"),
        "usbipd" => ("usbipd-win", "devices"),
        "fwupd" => ("fwupd", "devices"),
        "modemmanager" => ("ModemManager", "devices"),
        "window" => ("Window libraries", "installer app"),
        _ => ("", ""),
    }
}

impl Check {
    /// The table's last two cells: the state, and how to get what is not
    /// there. `detail` is "what is wrong; what to do" where both are known.
    fn cells(&self) -> (String, String) {
        let parts: Vec<&str> = self.detail.split("; ").collect();
        match self.state {
            State::Ready if self.name == "disk" => (self.detail.split(" free").next().unwrap_or("").to_owned(), String::new()),
            // The version, where there is one to say.
            State::Ready if self.name == "python" => (self.detail.split(" at ").next().filter(|v| !v.is_empty()).unwrap_or("ready").to_owned(), String::new()),
            State::Ready => ("ready".into(), String::new()),
            // The command, without what it runs.
            State::Missing => {
                let setup = self.setup.as_deref().unwrap_or("");
                (parts[parts.len() - 1].to_owned(), setup.split_once("  (").map_or(setup, |(command, _)| command).to_owned())
            }
            State::Yours if parts.len() > 1 => (parts[parts.len() - 2].to_owned(), parts[parts.len() - 1].to_owned()),
            State::Yours => (self.detail.clone(), String::new()),
        }
    }
}

impl Report for Doctor {
    fn human(&self) -> Vec<u8> {
        let mut text = String::new();
        for line in &self.done {
            let _ = writeln!(text, "{line}");
        }
        // What is for the same thing stands together.
        let mut checks: Vec<&Check> = self.checks.iter().collect();
        checks.sort_by_key(|check| ["devices", "building", "SSH"].iter().position(|p| *p == words(check.name).1));
        let cells: Vec<(String, String)> = checks.iter().map(|check| check.cells()).collect();
        let rows: Vec<Vec<Cell>> = checks
            .iter()
            .zip(&cells)
            .map(|(check, (state, get))| {
                let (name, purpose) = words(check.name);
                let (colour, how) = match check.state {
                    State::Ready => (Style::Board, Style::Plain),
                    State::Missing => (Style::Number, Style::Mode),
                    State::Yours => (Style::Bad, Style::Plain),
                };
                vec![Cell::plain(name), Cell::plain(purpose), Cell::styled(state, colour), Cell::styled(get, how)]
            })
            .collect();
        let _ = writeln!(text, "{}", table::render_list(&["Check", "For", "State", "Get it"], &rows));
        text.into_bytes()
    }
}

fn on_path(tool: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).map(|dir| dir.join(tool)).find(|path| path.is_file())
}

/// The package manager this computer has, and the command that installs
/// with it. macOS: glu, then Homebrew; Linux: apt, dnf or pacman, with sudo.
fn package_manager() -> Option<(&'static str, Vec<String>)> {
    let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    if cfg!(target_os = "macos") {
        let glu = on_path("glu").or_else(|| Some(PathBuf::from("/opt/glustore/bin/glu")).filter(|p| p.is_file()));
        if let Some(glu) = glu {
            return Some(("glu", vec![glu.to_string_lossy().into_owned(), "install".into(), "--yes".into()]));
        }
        return on_path("brew").map(|brew| ("brew", vec![brew.to_string_lossy().into_owned(), "install".into()]));
    }
    [
        ("apt", words(&["sudo", "apt-get", "install", "-y"])),
        ("dnf", words(&["sudo", "dnf", "install", "-y"])),
        ("pacman", words(&["sudo", "pacman", "-S", "--needed", "--noconfirm"])),
        ("zypper", words(&["sudo", "zypper", "--non-interactive", "install"])),
        ("apk", words(&["sudo", "apk", "add"])),
        ("xbps", words(&["sudo", "xbps-install", "-y"])),
    ]
    .into_iter()
    .find(|(_, argv)| on_path(&argv[1]).is_some())
}

/// What a tool's packages are called by each package manager.
fn packages(tool: &str, manager: &str) -> Option<Vec<&'static str>> {
    Some(match (tool, manager) {
        ("podman", _) => vec!["podman"],
        ("git", _) => vec!["git"],
        ("python", "glu" | "brew" | "pacman") => vec!["python"],
        ("python", _) => vec!["python3"],
        // Linux only: on macOS it is part of the system.
        ("usbmuxd", "glu" | "brew") => return None,
        ("usbmuxd", _) => vec!["usbmuxd"],
        // The installer's and the launcher's window: xkbcommon and xcb.
        ("window", "apt" | "zypper") => vec!["libxkbcommon-x11-0", "libxkbcommon0", "libxcb1"],
        ("window", "dnf" | "pacman" | "apk" | "xbps") => vec!["libxkbcommon-x11", "libxkbcommon", "libxcb"],
        _ => return None,
    })
}

/// The command that installs `tool`'s package, or why there is none.
fn install_command(tool: &str) -> std::result::Result<Vec<String>, String> {
    let Some((manager, mut argv)) = package_manager() else {
        return Err(match cfg!(target_os = "macos") {
            true => format!("install glu or Homebrew (https://brew.sh), which install {tool}"),
            false => format!("install {tool} with your system's package manager"),
        });
    };
    argv.extend(packages(tool, manager).ok_or_else(|| format!("install {tool} yourself"))?.into_iter().map(str::to_owned));
    Ok(argv)
}

/// A tool a package provides: found, or the package to install.
fn tool(name: &'static str, program: &str, needed_for: &'static str) -> Check {
    match on_path(program) {
        Some(path) => Check { name, state: State::Ready, needed_for, detail: path.display().to_string(), setup: None },
        None => match install_command(name) {
            Ok(argv) => Check {
                name,
                state: State::Missing,
                needed_for,
                detail: format!("{program} is not on PATH"),
                setup: Some(format!("orchard setup {name}  ({})", argv.join(" "))),
            },
            Err(how) => Check { name, state: State::Yours, needed_for, detail: format!("{program} is not on PATH; {how}"), setup: None },
        },
    }
}

/// A system service that, while it runs, can take the device from orchard as
/// it comes back on USB between modes. Stopping it is the person's call:
/// orchard doesn't change the computer's services.
fn service(name: &'static str, unit: &str, needed_for: &'static str, running: bool) -> Check {
    match running {
        false => Check { name, state: State::Ready, needed_for, detail: format!("{unit} is not running"), setup: None },
        true => Check { name, state: State::Yours, needed_for, detail: format!("running; sudo systemctl stop {unit}"), setup: None },
    }
}

/// Whether systemd runs `unit`; no systemd reads as not running.
fn running(unit: &str) -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", unit]).status().is_ok_and(|status| status.success())
}

/// What Podman says about its VM.
enum Machine {
    State(String),
    Absent,
    /// It did not answer in time, as when the VM hangs.
    Silent,
}

fn podman_machine() -> Machine {
    let mut ask = Command::new("podman");
    ask.args(["machine", "inspect", "--format", "{{.State}}"]);
    match orchard_build::within(&mut ask, orchard_build::PODMAN_ANSWERS) {
        Ok(Some(out)) if out.status.success() => Machine::State(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        Ok(None) => Machine::Silent,
        _ => Machine::Absent,
    }
}

/// Every check, in the order they are shown.
/// The libraries the installer's and the launcher's window need on Linux;
/// only asked for by name, since the command line doesn't need them.
fn window_check() -> Check {
    const FOR: &str = "the graphical installer and the launcher: their window";
    const LIBRARIES: [&str; 3] = ["libxkbcommon-x11.so.0", "libxkbcommon.so.0", "libxcb.so.1"];
    const DIRS: [&str; 8] = ["/usr/lib", "/usr/lib64", "/lib", "/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/lib/x86_64-linux-gnu", "/lib/aarch64-linux-gnu"];
    let missing: Vec<&str> = LIBRARIES.into_iter().filter(|lib| !DIRS.iter().any(|d| Path::new(d).join(lib).exists())).collect();
    if !cfg!(target_os = "linux") || missing.is_empty() {
        return Check { name: "window", state: State::Ready, needed_for: FOR, detail: "found".into(), setup: None };
    }
    let detail = format!("{} not found", missing.join(", "));
    match install_command("window") {
        Ok(argv) => Check { name: "window", state: State::Missing, needed_for: FOR, detail, setup: Some(format!("orchard setup window  ({})", argv.join(" "))) },
        Err(how) => Check { name: "window", state: State::Yours, needed_for: FOR, detail: format!("{detail}; {how}"), setup: None },
    }
}

/// WSL only: usbipd-win, which hands the device to WSL in each of its
/// USB identities.
fn usbipd_check() -> Option<Check> {
    use orchard_usb::wsl::Status;
    const FOR: &str = "every command that works on a device: Windows hands it to WSL in each of its modes";
    let check = |state, detail: &str, setup: Option<&str>| Check { name: "usbipd", state, needed_for: FOR, detail: detail.into(), setup: setup.map(str::to_owned) };
    Some(match orchard_usb::wsl::status() {
        Status::NotWsl => return None,
        Status::NoInterop => check(State::Yours, "WSL can't start Windows programs; turn interop on in /etc/wsl.conf", None),
        Status::NotInstalled => check(State::Missing, "usbipd-win is not installed", Some("orchard setup usbipd  (winget.exe install usbipd; Windows asks once)")),
        Status::NotShared(n) => check(State::Missing, &format!("{n} of the device's USB identities are not shared with WSL"), Some("orchard setup usbipd  (Windows asks once)")),
        Status::Ready(ports) if ports.is_empty() => check(State::Ready, "every USB identity of the device is shared with WSL", None),
        Status::Ready(ports) => check(State::Ready, &format!("every USB identity of the device is shared with WSL; attached at {}", ports.join(", ")), None),
    })
}

fn usb_check(uses_rule: bool, needed: impl FnOnce() -> bool) -> Check {
    const FOR: &str = "every command that works on a device: your account may open it on USB";
    if !uses_rule {
        return Check {
            name: "usb",
            state: State::Ready,
            needed_for: FOR,
            detail: "running as root; run orchard setup usb as your regular user to configure USB access".into(),
            setup: None,
        };
    }
    match needed() {
        false => Check { name: "usb", state: State::Ready, needed_for: FOR, detail: orchard_runtime::usb_access::RULES.into(), setup: None },
        true => Check {
            name: "usb",
            state: State::Missing,
            needed_for: FOR,
            detail: format!("{} is not there, or not this version's", orchard_runtime::usb_access::RULES),
            setup: Some("orchard setup usb  (installs the udev rule; asks for your password)".into()),
        },
    }
}

const FWUPD: &str = "install, launch: fwupd can claim the device's USB interface while it starts (DFU, Pongo)";
const MODEMMANAGER: &str = "install, launch: ModemManager probes the device's USB serial console and keeps it busy";

/// What a build runs: Python, git and Podman.
fn build_tools() -> Vec<Check> {
    let mut found = Vec::new();
    const PYTHON: &str = "build, inputs: orchard's recipes are Python scripts (3.11 or newer)";
    found.push(match orchard_build::python() {
        Ok(python) => {
            // Its version, which the search above found to be new enough.
            let asked = Command::new(&python).args(["-c", "import sys; print('%d.%d.%d' % sys.version_info[:3])"]).output();
            let version = asked.ok().filter(|out| out.status.success()).map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned()).unwrap_or_default();
            Check { name: "python", state: State::Ready, needed_for: PYTHON, detail: format!("{version} at {}", python.display()), setup: None }
        }
        Err(e) => match install_command("python") {
            Ok(argv) => Check {
                name: "python",
                state: State::Missing,
                needed_for: PYTHON,
                detail: e.message,
                setup: Some(format!("orchard setup python  ({})", argv.join(" "))),
            },
            Err(how) => Check { name: "python", state: State::Yours, needed_for: PYTHON, detail: format!("{}; {how}", e.message), setup: None },
        },
    });
    found.push(tool("git", "git", "build, inputs: fetch the kernel's source and tell a checkout's state"));
    const PODMAN: &str = "build, inputs: the recipes compile in containers";
    let mut podman = tool("podman", "podman", PODMAN);
    if podman.state == State::Ready && cfg!(target_os = "macos") {
        let missing = match podman_machine() {
            Machine::State(state) if state == "running" => None,
            Machine::State(state) => Some((format!("VM {state}"), "podman machine start")),
            Machine::Absent => Some(("no VM".to_owned(), "podman machine init, then start")),
            Machine::Silent => {
                podman.state = State::Yours;
                podman.detail = "it does not answer; its VM may hang: podman machine stop, then start".into();
                None
            }
        };
        if let Some((detail, how)) = missing {
            podman.state = State::Missing;
            podman.detail = detail;
            podman.setup = Some(format!("orchard setup podman  ({how})"));
        }
    }
    found.push(podman);
    found
}

/// Whether a build has the space it needs.
fn disk_check(cache: &Path) -> Check {
    const DISK: &str = "build: a build that runs out of space halfway leaves broken work behind";
    let needed = orchard_build::manage::min_free();
    let free = orchard_cache::component::free_space(cache).map(|bytes| bytes as f64 / 1e9);
    match free {
        Ok(free) if free >= needed => Check { name: "disk", state: State::Ready, needed_for: DISK, detail: format!("{free:.0} GB free at {}", cache.display()), setup: None },
        Ok(free) => Check {
            name: "disk",
            state: State::Yours,
            needed_for: DISK,
            detail: format!("{free:.1} GB free of the {needed:.0} a build needs; orchard cache prune"),
            setup: None,
        },
        Err(e) => Check { name: "disk", state: State::Yours, needed_for: DISK, detail: e.to_string(), setup: None },
    }
}

fn checks(cache: &Path) -> Vec<Check> {
    let mut found = Vec::new();
    if cfg!(target_os = "linux") {
        found.push(usb_check(orchard_runtime::usb_access::current_user_uses_usb_rule(), orchard_runtime::usb_access::needed));
    }
    if let Some(check) = usbipd_check() {
        found.push(check);
    }
    if cfg!(target_os = "linux") {
        // Optional: without it orchard talks to devices running iOS itself
        // (its own usbmux, runtime usbmux.rs), so it is never missing.
        let mut usbmuxd = tool("usbmuxd", "usbmuxd", "install: reaching a device running iOS on USB (optional: orchard does it itself without usbmuxd)");
        if usbmuxd.state != State::Ready {
            usbmuxd = Check { state: State::Ready, detail: "not installed: orchard talks to devices running iOS itself".to_owned(), setup: None, ..usbmuxd };
        }
        found.push(usbmuxd);
        found.push(service("fwupd", "fwupd", FWUPD, running("fwupd")));
        // Orchard's USB rule tells ModemManager to leave the device alone.
        let in_the_way = running("ModemManager") && !orchard_runtime::usb_access::keeps_modemmanager_away();
        found.push(service("modemmanager", "ModemManager", MODEMMANAGER, in_the_way));
    }
    // Nothing builds on iOS (build.rs refuses): what builds need is not missing there.
    let builds = !cfg!(target_os = "ios");
    if builds {
        found.extend(build_tools());
    }
    const SSH: &str = "install --ssh, and a RAM payload with the USB session: this computer's key";
    found.push(match on_path("ssh-keygen") {
        Some(path) => Check { name: "ssh", state: State::Ready, needed_for: SSH, detail: path.display().to_string(), setup: None },
        None => Check { name: "ssh", state: State::Yours, needed_for: SSH, detail: "ssh-keygen is not on PATH; install OpenSSH".into(), setup: None },
    });
    if builds {
        found.push(disk_check(cache));
    }
    found
}

fn cache_dir(global: &Global) -> Result<PathBuf> {
    Ok(Store::open(global.cache.as_deref())?.dir().to_owned())
}

fn report(global: &Global, done: Vec<String>) -> Result<Output> {
    let checks = checks(&cache_dir(global)?);
    Ok(Doctor { ready: checks.iter().all(|c| c.state == State::Ready), checks, done }.into())
}

/// What this computer has and lacks; changes nothing.
pub fn doctor(global: &Global) -> Result<Output> {
    report(global, Vec::new())
}

fn run(argv: &[String], done: &mut Vec<String>) -> Result<()> {
    let line = argv.join(" ");
    // Said before it runs: it may ask for a password.
    let _ = writeln!(std::io::stderr(), "+ {line}");
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .status()
        .map_err(|e| Error::new(Code::NotFound, e.to_string()).context(&argv[0]))?;
    if !status.success() {
        return Err(Error::new(Code::Refused, format!("{line} failed ({status})")));
    }
    done.push(format!("ran: {line}"));
    Ok(())
}

/// For the install scripts: what of `names` is missing, gotten with one
/// command once the person says yes on the terminal. Without a terminal, or
/// on no, the command is said instead; nothing here fails the script.
fn ask_setup(known: &[Check], names: &[String]) -> ! {
    let manager = package_manager();
    let mut argv: Vec<String> = manager.as_ref().map(|(_, prefix)| prefix.clone()).unwrap_or_default();
    let mut missing = Vec::new();
    for check in known.iter().filter(|c| names.iter().any(|n| n == c.name)) {
        if check.name == "usbipd" {
            if check.state == State::Missing {
                ask_usbipd(check);
            }
            continue;
        }
        let found = manager.as_ref().and_then(|(m, _)| packages(check.name, m));
        match (&check.state, found) {
            (State::Ready, _) => {}
            (State::Missing, Some(found)) => {
                argv.extend(found.into_iter().map(str::to_owned));
                missing.push(check);
            }
            _ => {
                let _ = writeln!(std::io::stderr(), "{}: {} (needed for {})", check.name, check.detail, check.needed_for);
            }
        }
    }
    if missing.is_empty() {
        std::process::exit(0);
    }
    let line = argv.join(" ");
    for check in &missing {
        let _ = writeln!(std::io::stderr(), "{} is missing: needed for {}.", check.name, check.needed_for);
    }
    let answer = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").ok().and_then(|mut tty| {
        use std::io::{BufRead, Write};
        write!(tty, "Install it now with: {line}  [Y/n] ").ok()?;
        tty.flush().ok()?;
        let mut reply = String::new();
        std::io::BufReader::new(tty).read_line(&mut reply).ok()?;
        Some(reply.trim().to_ascii_lowercase())
    });
    match answer.as_deref() {
        Some("" | "y" | "yes") => {
            if let Err(e) = run(&argv, &mut Vec::new()) {
                let _ = writeln!(std::io::stderr(), "{e}. Install it yourself: {line}");
            }
        }
        _ => {
            let _ = writeln!(std::io::stderr(), "Install it later with: {line}");
        }
    }
    std::process::exit(0)
}

/// The install script on WSL: usbipd-win, from winget after a yes. Sharing
/// the device's identities happens when a command first looks for one.
fn ask_usbipd(check: &Check) {
    if check.detail != "usbipd-win is not installed" {
        return;
    }
    let line = "winget.exe install usbipd";
    let _ = writeln!(std::io::stderr(), "usbipd is missing: needed for {}.", check.needed_for);
    let answer = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").ok().and_then(|mut tty| {
        use std::io::{BufRead, Write};
        write!(tty, "Install it now with: {line}  [Y/n] ").ok()?;
        tty.flush().ok()?;
        let mut reply = String::new();
        std::io::BufReader::new(tty).read_line(&mut reply).ok()?;
        Some(reply.trim().to_ascii_lowercase())
    });
    match answer.as_deref() {
        Some("" | "y" | "yes") => {
            if let Err(e) = run(&usbipd_install(), &mut Vec::new()) {
                let _ = writeln!(std::io::stderr(), "{e}. Install it yourself: {line}");
            }
        }
        _ => {
            let _ = writeln!(std::io::stderr(), "Install it later with: {line}");
        }
    }
}

fn usbipd_install() -> Vec<String> {
    ["winget.exe", "install", "usbipd"].map(str::to_owned).to_vec()
}

/// Gets the named things, one by one; without a name, shows what there is.
pub fn setup(global: &Global, names: &[String], ask: bool) -> Result<Output> {
    let cache = cache_dir(global)?;
    let mut known = checks(&cache);
    known.push(window_check());
    if ask {
        ask_setup(&known, names);
    }
    let mut done = Vec::new();
    for name in names {
        let Some(check) = known.iter().find(|c| c.name == name) else {
            let names: Vec<&str> = known.iter().map(|c| c.name).collect();
            return Err(Error::new(Code::InvalidInput, format!("no {name} to set up; there are: {}", names.join(", "))));
        };
        match check.state {
            State::Ready => done.push(format!("{name}: ready already ({})", check.detail)),
            State::Yours => return Err(Error::new(Code::Unsupported, format!("{name}: {}", check.detail)).hint("orchard cannot do this one for you")),
            State::Missing => match name.as_str() {
                "usb" => {
                    let _ = writeln!(std::io::stderr(), "+ install {} (asks for your password)", orchard_runtime::usb_access::RULES);
                    orchard_runtime::usb_access::request()?;
                    done.push(format!("installed {}; reconnect a device that is plugged in", orchard_runtime::usb_access::RULES));
                }
                "usbipd" => {
                    if check.detail == "usbipd-win is not installed" {
                        run(&usbipd_install(), &mut done)?;
                    }
                    let _ = writeln!(std::io::stderr(), "+ usbipd policy add … (Windows asks once)");
                    let shared = orchard_usb::wsl::share_now().map_err(|e| Error::new(Code::Refused, e))?;
                    done.push(shared);
                }
                "podman" if on_path("podman").is_some() => {
                    // Installed, but macOS runs its containers in a VM.
                    if matches!(podman_machine(), Machine::Absent) {
                        run(&["podman".into(), "machine".into(), "init".into()], &mut done)?;
                    }
                    run(&["podman".into(), "machine".into(), "start".into()], &mut done)?;
                }
                tool => {
                    let argv = install_command(tool).map_err(|how| Error::new(Code::Unsupported, how))?;
                    run(&argv, &mut done)?;
                    if tool == "podman" && cfg!(target_os = "macos") {
                        run(&["podman".into(), "machine".into(), "init".into()], &mut done)?;
                        run(&["podman".into(), "machine".into(), "start".into()], &mut done)?;
                    }
                }
            },
        }
    }
    report(global, done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_setup_explains_how_to_configure_the_regular_account() {
        let check = usb_check(false, || panic!("root must skip the rule check"));
        assert!(matches!(check.state, State::Ready));
        assert!(check.detail.contains("run orchard setup usb as your regular user"));
        assert!(check.setup.is_none());
    }

    #[test]
    fn packages_are_named_as_each_manager_names_them() {
        assert_eq!(packages("python", "apt"), Some(vec!["python3"]));
        assert_eq!(packages("python", "glu"), Some(vec!["python"]));
        assert_eq!(packages("podman", "dnf"), Some(vec!["podman"]));
        assert_eq!(packages("ssh", "apt"), None);
        assert_eq!(packages("usbmuxd", "xbps"), Some(vec!["usbmuxd"]));
        assert_eq!(packages("usbmuxd", "brew"), None);
        assert_eq!(packages("window", "apt"), Some(vec!["libxkbcommon-x11-0", "libxkbcommon0", "libxcb1"]));
        assert_eq!(packages("window", "pacman"), Some(vec!["libxkbcommon-x11", "libxkbcommon", "libxcb"]));
    }

    #[test]
    fn every_check_says_what_it_is_for_and_a_missing_one_how_to_get_it() {
        let dir = std::env::temp_dir();
        let found = checks(&dir);
        let names: Vec<&str> = found.iter().map(|c| c.name).collect();
        for name in ["python", "git", "podman", "ssh", "disk"] {
            assert!(names.contains(&name), "{name}");
        }
        assert_eq!(names.contains(&"usb"), cfg!(target_os = "linux"));
        for check in &found {
            assert!(!check.needed_for.is_empty() && !check.detail.is_empty(), "{}", check.name);
            assert_eq!(check.state == State::Missing, check.setup.is_some(), "{}", check.name);
        }
        let text = String::from_utf8(Doctor { ready: false, checks: found, done: vec!["ran: x".into()] }.human()).unwrap();
        assert!(text.starts_with("ran: x\n┌"), "{text}");
        assert!(text.contains("│ Check ") && text.contains("│ git ") && text.contains("│ building │"), "{text}");
    }

    #[test]
    fn a_running_service_that_takes_the_device_says_how_to_stop_it() {
        let stopped = service("fwupd", "fwupd", FWUPD, false);
        assert_eq!((stopped.state, stopped.cells()), (State::Ready, ("ready".into(), String::new())));
        let busy = service("modemmanager", "ModemManager", MODEMMANAGER, true);
        assert_eq!(busy.state, State::Yours);
        assert!(busy.setup.is_none());
        assert_eq!(busy.cells(), ("running".into(), "sudo systemctl stop ModemManager".into()));
        assert_eq!(words(busy.name), ("ModemManager", "devices"));
    }

    #[test]
    fn a_check_reads_as_a_state_and_how_to_get_it() {
        let check = |state, detail: &str, setup: Option<&str>| Check { name: "podman", state, needed_for: "x", detail: detail.into(), setup: setup.map(str::to_owned) };
        assert_eq!(check(State::Ready, "/usr/bin/podman", None).cells(), ("ready".into(), String::new()));
        assert_eq!(
            check(State::Missing, "VM stopped", Some("orchard setup podman  (podman machine start)")).cells(),
            ("VM stopped".into(), "orchard setup podman".into())
        );
        assert_eq!(
            check(State::Yours, "it does not answer; its VM may hang: podman machine stop, then start", None).cells(),
            ("it does not answer".into(), "its VM may hang: podman machine stop, then start".into())
        );
        let disk = Check { name: "disk", state: State::Ready, needed_for: "x", detail: "30 GB free at /cache".into(), setup: None };
        assert_eq!(disk.cells().0, "30 GB");
        let python = Check { name: "python", state: State::Ready, needed_for: "x", detail: "3.14.0 at /usr/bin/python3.14".into(), setup: None };
        assert_eq!(python.cells().0, "3.14.0");
    }
}
