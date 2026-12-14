//! Linux: the device's USB node, as the exploit tools see it. Each new
//! stage (DFU after a replug, Pongo, the device back after checkm8) is a new
//! node, which appears a moment before udev applies Orchard's rule
//! (usb_access.rs) and gives this account access. orchard's own opens wait
//! for that (orchard_usb's `denied_a_while`); a tool orchard starts is
//! started only once the node opens, and a tool that was refused in that
//! moment anyway is named as such, with the fix, instead of what followed.
use orchard_cache::{Code, Error};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a new node may stay refused: udev takes milliseconds.
pub(crate) const ACCESS_WAIT: Duration = Duration::from_secs(5);

/// What the account does about it: the rule, else the start as root.
pub(crate) fn fix() -> String {
    format!("Install Orchard's USB rule with `orchard setup usb` and reconnect the device. If it is installed already, start orchard as root: the tool opened the device again before the rule applied. sudo does not find orchard by its name, so give it the whole path and your home folder: `{}` and what you ran after `orchard`.", as_root())
}

/// The start of the command line that runs this orchard as root with the
/// user's own folders: sudo looks for programs in its own places only
/// ("sudo: orchard: command not found") and would take root's home.
fn as_root() -> String {
    let program = std::env::current_exe().map_or_else(|_| "orchard".to_owned(), |path| path.display().to_string());
    // A path with a space in it is one word only in quotes.
    let program = if program.contains(' ') { format!("\"{program}\"") } else { program };
    format!("sudo env \"HOME=$HOME\" {program}")
}

/// The usbfs node of the device at sysfs `location` ("9-3"):
/// `/dev/bus/usb/009/086`. None when the device isn't there (any more).
fn node(location: &str, sysfs: &Path, dev: &Path) -> Option<PathBuf> {
    if location.is_empty() || location.contains('/') || location.starts_with("0x") {
        return None;
    }
    let read = |name: &str| std::fs::read_to_string(sysfs.join(location).join(name)).ok()?.trim().parse::<u32>().ok();
    Some(dev.join(format!("{:03}", read("busnum")?)).join(format!("{:03}", read("devnum")?)))
}

/// How the node opens for this account.
#[derive(Debug, PartialEq, Eq)]
enum Access {
    Open,
    Denied,
    /// No node (yet): the device is between stages, or gone.
    Absent,
}

fn access(node: Option<&Path>) -> Access {
    let Some(node) = node else { return Access::Absent };
    match std::fs::OpenOptions::new().read(true).write(true).open(node) {
        Ok(_) => Access::Open,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Access::Denied,
        Err(_) => Access::Absent,
    }
}

/// Waits up to `wait` while the node at `location` is refused. Err only when
/// it was refused the whole time; a device that isn't there is the tool's
/// to find (or not).
fn wait_at(location: &str, sysfs: &Path, dev: &Path, wait: Duration) -> Result<(), Error> {
    let until = Instant::now() + wait;
    loop {
        let path = node(location, sysfs, dev);
        match access(path.as_deref()) {
            Access::Denied if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            Access::Denied => return Err(denied(&path.map(|p| p.display().to_string()).unwrap_or_else(|| location.to_owned()))),
            Access::Open | Access::Absent => return Ok(()),
        }
    }
}

/// Before a tool takes the device at `location`: waits the moment udev may
/// still need to give this account access. Linux only.
pub(crate) fn wait_accessible(location: &str) -> Result<(), Error> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    wait_at(location, Path::new("/sys/bus/usb/devices"), Path::new("/dev/bus/usb"), ACCESS_WAIT)
}

/// The node stayed refused.
fn denied(node: &str) -> Error {
    Error::new(Code::Usb, format!("USB permission: this account may not open the device ({node}), and it got no access within {} s", ACCESS_WAIT.as_secs()))
        .hint(fix())
}

/// What checkra1n and palera1n say when the device's node refused them
/// (libusb's EACCES).
const REFUSED: [&str; 3] = ["EACCES", "LIBUSB_ERROR_ACCESS", "insufficient permissions"];

/// What a tool says once it has the device again after a refused open:
/// checkra1n 0.1337.3 tries again by itself ("DFU mode device found",
/// "Checkmate!"), and the refusal was not what failed.
const RECOVERED: [&str; 3] = ["device found", "found device", "checkmate"];

/// Whether `tool`'s log says the device's node refused it, without the tool
/// getting the device again after that.
pub(crate) fn refused_in(log: &str) -> bool {
    let Some(at) = REFUSED.iter().filter_map(|r| log.rfind(r)).max() else { return false };
    let after = log[at..].split_once('\n').map_or("", |(_, rest)| rest).to_ascii_lowercase();
    !RECOVERED.iter().any(|r| after.contains(r))
}

/// The failure of a start whose tool `name` was refused the device:
/// a USB permission timeout, with the fix, in place of what followed
/// (`then`: the tool timing out, Pongo not appearing, usbmuxd).
pub(crate) fn refused(name: &str, then: &Error) -> Error {
    Error::new(
        Code::Usb,
        format!("USB permission: {name} was refused the device when it reconnected on USB, before the computer gave this account access to it, and timed out ({})", then.message),
    )
    .hint(fix())
}

/// `failed` as the run's real failure: a USB permission timeout when the
/// tool's log at `log` shows it was refused the device.
pub(crate) fn explain(name: &str, log: &Path, failed: Error) -> Error {
    let text = std::fs::read(log).map(|t| String::from_utf8_lossy(&t).into_owned()).unwrap_or_default();
    if cfg!(target_os = "linux") && refused_in(&text) && !failed.message.starts_with("USB permission") {
        refused(name, &failed)
    } else {
        failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sysfs and /dev of one device at 9-3, bus 9 device 86.
    fn tree() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (sysfs, dev) = (dir.path().join("sys"), dir.path().join("dev"));
        std::fs::create_dir_all(sysfs.join("9-3")).unwrap();
        std::fs::write(sysfs.join("9-3/busnum"), "9\n").unwrap();
        std::fs::write(sysfs.join("9-3/devnum"), "86\n").unwrap();
        std::fs::create_dir_all(dev.join("009")).unwrap();
        let node = dev.join("009/086");
        std::fs::write(&node, b"").unwrap();
        (dir, sysfs, dev, node)
    }

    #[cfg(unix)]
    fn mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn the_node_is_found_from_the_port() {
        let (_dir, sysfs, dev, node) = tree();
        assert_eq!(node_at(&sysfs, &dev, "9-3"), Some(node));
        assert_eq!(node_at(&sysfs, &dev, "9-4"), None);
        assert_eq!(node_at(&sysfs, &dev, "0x14100000"), None, "a macOS location");
        assert_eq!(node_at(&sysfs, &dev, "../9-3"), None);
    }

    fn node_at(sysfs: &Path, dev: &Path, location: &str) -> Option<PathBuf> {
        node(location, sysfs, dev)
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_starts_once_udev_gave_access() {
        // root opens everything: nothing to see there.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (_dir, sysfs, dev, node) = tree();
        assert!(wait_at("9-3", &sysfs, &dev, Duration::ZERO).is_ok());
        // Refused, then opened by "udev" 300 ms later: waited for.
        mode(&node, 0o400);
        let later = node.clone();
        let udev = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            mode(&later, 0o600);
        });
        let started = Instant::now();
        assert!(wait_at("9-3", &sysfs, &dev, Duration::from_secs(5)).is_ok());
        assert!(started.elapsed() >= Duration::from_millis(250));
        udev.join().unwrap();
        // Refused for good: a USB permission error with the fix.
        mode(&node, 0o400);
        let error = wait_at("9-3", &sysfs, &dev, Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.code, Code::Usb);
        assert!(error.message.starts_with("USB permission: this account may not open the device ("));
        assert!(error.message.contains("009/086"));
        assert_eq!(error.hint, Some(fix()));
        // The command to run it as root names the program by its path.
        assert!(fix().contains("sudo env \"HOME=$HOME\" /"), "{}", fix());
        // Not there: the tool's to find.
        assert!(wait_at("9-4", &sysfs, &dev, Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn a_tool_refused_the_device_is_named_with_the_fix() {
        // orchard#416: checkra1n 0.12.4 right after the checkm8 trigger.
        assert!(refused_in("[Error]: Couldn't open USB interface due to EACCES. Run as root maybe? (error code: -75)"));
        assert!(refused_in("libusb: error [get_usbfs_fd] libusb couldn't open USB device /dev/bus/usb/009/086, errno=13 LIBUSB_ERROR_ACCESS"));
        assert!(!refused_in("<Error>: Timed out in state 1, assuming we are back to square one with this device. (error code: -31)"));
        // checkra1n 0.1337.3 opens it again by itself: not what failed.
        assert!(!refused_in("Couldn't open USB interface due to EACCES. Run as root maybe?\nDFU mode device disconnected\nDFU mode device found\nCheckmate!\n"));
        assert!(refused_in("Right before trigger\nCouldn't open USB interface due to EACCES. Run as root maybe?\nTimed out in state 1\n"));
        let then = Error::new(Code::NotFound, "usbmuxd is not running (Connection refused (os error 111))");
        let error = refused("checkra1n", &then);
        assert_eq!(error.code, Code::Usb);
        assert!(error.message.starts_with("USB permission: checkra1n was refused the device"));
        assert!(error.message.ends_with("timed out (usbmuxd is not running (Connection refused (os error 111)))"));
        assert!(error.to_string().contains("orchard setup usb"));
    }

    #[test]
    fn only_a_refused_run_is_explained_as_a_permission_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("palera1n.log");
        std::fs::write(&log, "Checkmate!\nCouldn't open USB interface due to EACCES. Run as root maybe?\nBooting PongoOS...\n").unwrap();
        let explained = explain("palera1n", &log, Error::new(Code::NotFound, "Pongo did not appear on USB"));
        if cfg!(target_os = "linux") {
            assert!(explained.message.starts_with("USB permission: palera1n was refused"));
            assert!(explained.message.contains("(Pongo did not appear on USB)"));
            // Once is enough.
            let again = explain("palera1n", &log, explained.clone());
            assert_eq!(again.message, explained.message);
        } else {
            assert_eq!(explained.message, "Pongo did not appear on USB", "macOS has no udev");
        }
        std::fs::write(&log, "Checkmate!\nBooting PongoOS...\n").unwrap();
        assert_eq!(explain("palera1n", &log, Error::new(Code::NotFound, "Pongo did not appear on USB")).message, "Pongo did not appear on USB");
    }
}
