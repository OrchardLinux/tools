//! Who else has a USB device open: what turns "another program is using the
//! device" (checkra1n's "Resource busy") into the program's name, on macOS
//! and Linux alike.
use std::path::Path;

/// The programs that have the device at `location` open, other than this
/// one, each with its process number. Looking sends nothing to the device.
///
/// macOS keeps every open of a USB device in its registry
/// (`IOUserClientCreator`). Linux has the device's usbfs node
/// (`/dev/bus/usb/BBB/DDD`) among the open files of each process holding
/// it (`/proc/PID/fd`); this account sees its own processes there, and
/// every process when it is root.
pub fn holders(location: &str) -> Vec<(u32, String)> {
    holders_but(location, std::process::id())
}

/// Every program that has the device at `location` open, this one
/// included: what a tool's "Resource busy" is explained with, where this
/// orchard holding the device itself would be a bug to show, not hide.
pub fn all_holders(location: &str) -> Vec<(u32, String)> {
    holders_but(location, 0)
}

fn holders_but(location: &str, own: u32) -> Vec<(u32, String)> {
    if cfg!(target_os = "macos") {
        let Some(wanted) = location.strip_prefix("0x").and_then(|l| u64::from_str_radix(l, 16).ok()) else { return Vec::new() };
        let Ok(output) = std::process::Command::new("/usr/sbin/ioreg").args(["-r", "-c", "IOUSBHostDevice", "-l", "-w0"]).output() else { return Vec::new() };
        return holders_in(&String::from_utf8_lossy(&output.stdout), wanted, own);
    }
    if cfg!(target_os = "linux") {
        return match node(location, Path::new(SYSFS), Path::new("/dev/bus/usb")) {
            Some(node) => holders_of(&node, Path::new("/proc"), own),
            None => Vec::new(),
        };
    }
    Vec::new()
}

/// The programs other than this one that have the file at `path` open (a
/// serial port): Linux from /proc, macOS from lsof.
pub fn file_holders(path: &Path) -> Vec<(u32, String)> {
    let own = std::process::id();
    if cfg!(target_os = "linux") {
        return holders_of(path, Path::new("/proc"), own);
    }
    if cfg!(target_os = "macos") {
        let Ok(out) = std::process::Command::new("/usr/sbin/lsof").arg("-Fpc").arg(path).output() else { return Vec::new() };
        return lsof_holders(&String::from_utf8_lossy(&out.stdout), own);
    }
    Vec::new()
}

/// From `lsof -Fpc`: "p812" then "cname" for each process.
fn lsof_holders(text: &str, own: u32) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<u32>().ok().filter(|p| *p != own);
        } else if let (Some(name), Some(p)) = (line.strip_prefix('c'), pid) {
            found.push((p, name.to_owned()));
        }
    }
    found
}

/// Where Linux lists USB devices by port ("3-3").
const SYSFS: &str = "/sys/bus/usb/devices";

/// The usbfs node of the device at sysfs `location` ("3-3"):
/// `/dev/bus/usb/003/007`. None when it isn't there (any more).
pub fn node(location: &str, sysfs: &Path, dev: &Path) -> Option<std::path::PathBuf> {
    if location.is_empty() || location.contains('/') || location.starts_with("0x") {
        return None;
    }
    let read = |name: &str| std::fs::read_to_string(sysfs.join(location).join(name)).ok()?.trim().parse::<u32>().ok();
    Some(dev.join(format!("{:03}", read("busnum")?)).join(format!("{:03}", read("devnum")?)))
}

/// The processes under `proc` with `node` among their open files, leaving
/// out process `own`; each named by its `comm`.
fn holders_of(node: &Path, proc: &Path, own: u32) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(proc) else { return found };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid == own {
            continue;
        }
        // Another account's process: its open files can't be read, skipped.
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else { continue };
        if fds.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|target| target == node)) {
            let name = std::fs::read_to_string(entry.path().join("comm")).map_or_else(|_| format!("process {pid}"), |c| c.trim().to_owned());
            found.push((pid, name));
        }
    }
    found.sort();
    found
}

/// From `ioreg -r -c IOUSBHostDevice -l`: who has the device with location
/// id `wanted` open, leaving out process `own`.
fn holders_in(registry: &str, wanted: u64, own: u32) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    // The devices this line is in, outermost first: how far in each starts,
    // and whether it is the wanted one, once its location was read. What has
    // a device open is below it, and so is every device behind a hub.
    let mut within: Vec<(usize, Option<bool>)> = Vec::new();
    for line in registry.lines() {
        if let Some(depth) = line.find("+-o ") {
            within.retain(|(outer, _)| *outer < depth);
            if depth == 0 || line.contains("<class IOUSBHostDevice,") {
                within.push((depth, None));
            }
            continue;
        }
        let value = |key: &str| line.split_once(key).map(|(_, v)| v.trim().trim_start_matches('=').trim().trim_matches('"').to_owned());
        if let Some((_, wants @ None)) = within.last_mut() {
            *wants = value("\"locationID\"").map(|id| id.parse() == Ok(wanted));
        }
        let here = matches!(within.last(), Some((_, Some(true))));
        if let Some(creator) = value("\"IOUserClientCreator\"").filter(|_| here) {
            // "pid 4683, Brave Browser"
            if let Some((pid, name)) = creator.strip_prefix("pid ").and_then(|c| c.split_once(", ")) {
                if let Ok(pid) = pid.parse::<u32>() {
                    if pid != own && !found.iter().any(|(p, _)| *p == pid) {
                        found.push((pid, name.to_owned()));
                    }
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_names_who_has_the_device_open() {
        let registry = "+-o m1n1 uartproxy@02100000  <class IOUSBHostDevice, id 0x1>\n  | {\n  |   \"locationID\" = 34603008\n  | }\n  +-o Brave Browser  <class AppleUSBHostDeviceUserClient, id 0x2>\n  |   {\n  |     \"IOUserClientCreator\" = \"pid 4683, Brave Browser\"\n  |   }\n  +-o IOUSBHostInterface@0  <class IOUSBHostInterface, id 0x3>\n  | |   \"locationID\" = 34603008\n  |   +-o x  <class AppleUSBHostInterfaceUserClient>\n  |       \"IOUserClientCreator\" = \"pid 77, orchard-app\"\n+-o Keyboard@01100000  <class IOUSBHostDevice, id 0x9>\n  |   \"locationID\" = 17825792\n  +-o y  <class AppleUSBHostDeviceUserClient>\n  |     \"IOUserClientCreator\" = \"pid 5, Other\"\n";
        // The device at 0x2100000: the browser, and not this program itself.
        assert_eq!(holders_in(registry, 0x2100000, 77), vec![(4683, "Brave Browser".to_owned())]);
        assert_eq!(holders_in(registry, 0x1100000, 77), vec![(5, "Other".to_owned())]);
        assert!(holders_in(registry, 0x3300000, 77).is_empty());
    }

    /// macOS lists a device behind a hub below the hub, not at the left edge.
    #[test]
    fn a_device_behind_a_hub_is_found_too() {
        let registry = "+-o USB2.0 Hub@01100000  <class IOUSBHostDevice, id 0x1>\n  | {\n  |   \"locationID\" = 17825792\n  | }\n  +-o AppleUSB20Hub@01100000  <class AppleUSB20Hub, id 0x2>\n  | +-o AppleUSB20HubPort@01130000  <class AppleUSB20HubPort, id 0x3>\n  | | |   \"locationID\" = 18022400\n  | | +-o iPad@01130000  <class IOUSBHostDevice, id 0x4>\n  | |   |   \"locationID\" = 18022400\n  | |   +-o ChatGPT  <class AppleUSBHostDeviceUserClient, id 0x5>\n  | |         \"IOUserClientCreator\" = \"pid 87611, ChatGPT\"\n  +-o Other  <class AppleUSBHostDeviceUserClient, id 0x6>\n        \"IOUserClientCreator\" = \"pid 5, Other\"\n";
        assert_eq!(holders_in(registry, 0x1130000, 77), vec![(87611, "ChatGPT".to_owned())]);
        // The hub's own, listed after the device behind it.
        assert_eq!(holders_in(registry, 0x1100000, 77), vec![(5, "Other".to_owned())]);
    }

    #[test]
    fn lsof_names_who_has_a_file_open() {
        assert_eq!(lsof_holders("p812\ncscreen\np77\ncorchard\n", 77), vec![(812, "screen".to_owned())]);
    }

    #[cfg(unix)]
    #[test]
    fn linux_names_who_has_the_node_open() {
        let dir = tempfile::tempdir().unwrap();
        let (sysfs, dev, proc) = (dir.path().join("sys"), dir.path().join("dev"), dir.path().join("proc"));
        std::fs::create_dir_all(sysfs.join("3-3")).unwrap();
        std::fs::write(sysfs.join("3-3/busnum"), "3\n").unwrap();
        std::fs::write(sysfs.join("3-3/devnum"), "7\n").unwrap();
        std::fs::create_dir_all(dev.join("003")).unwrap();
        let node = node("3-3", &sysfs, &dev).unwrap();
        assert_eq!(node, dev.join("003/007"));
        std::fs::write(&node, b"").unwrap();
        assert_eq!(super::node("0x14100000", &sysfs, &dev), None, "a macOS location");
        assert_eq!(super::node("../3-3", &sysfs, &dev), None);
        // 812 holds the node, 900 another file, 77 is this program.
        let process = |pid: &str, comm: &str, target: &Path| {
            std::fs::create_dir_all(proc.join(pid).join("fd")).unwrap();
            std::fs::write(proc.join(pid).join("comm"), format!("{comm}\n")).unwrap();
            std::os::unix::fs::symlink(target, proc.join(pid).join("fd/5")).unwrap();
        };
        process("812", "fwupd", &node);
        process("900", "bash", &dir.path().join("other"));
        process("77", "orchard", &node);
        std::fs::create_dir_all(proc.join("self")).unwrap();
        assert_eq!(holders_of(&node, &proc, 77), vec![(812, "fwupd".to_owned())]);
    }
}
