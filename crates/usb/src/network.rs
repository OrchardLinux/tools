//! The host's network interface for the USB Ethernet function of a device.
//!
//! Every Orchard system on USB has the same address on its own little
//! network (172.16.42.1), so with two devices on the cable the address alone
//! does not say which one answers. The interface does: it is found by the
//! device's USB location, as its serial port is.
use crate::{Device, Mode};

/// The network interface of each device running Linux, in the order given.
/// None for any other device, for one without a network function, and when
/// the host cannot tell.
pub fn network_interfaces(devices: &[Device]) -> Vec<Option<String>> {
    if !devices.iter().any(|d| d.mode == Mode::Linux) {
        return vec![None; devices.len()];
    }
    let lookup = lookup();
    devices
        .iter()
        .map(|d| (d.mode == Mode::Linux).then(|| lookup(&d.location)).flatten())
        .collect()
}

/// A name the host gives a network interface, never something a shell or
/// `ssh` would read as more than a word.
pub fn interface_name(name: &str) -> bool {
    name.len() <= 15
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The name macOS gives an Ethernet interface: `en` and a number. Other
/// things below a USB device have BSD names too (`disk4`).
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn ethernet_name(name: &str) -> bool {
    name.strip_prefix("en").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(target_vendor = "apple")]
fn lookup() -> impl Fn(&str) -> Option<String> {
    let registry = crate::serial_port::registry::read_or_say();
    move |location| {
        let location = u64::from_str_radix(location.strip_prefix("0x")?, 16).ok()?;
        crate::serial_port::registry::network_interface(registry.as_ref()?, location)
    }
}

/// On Linux each interface's `device` link ends in the USB interface it
/// belongs to.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn lookup() -> impl Fn(&str) -> Option<String> {
    lookup_in(std::path::Path::new("/sys/class/net"))
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn lookup_in(net: &std::path::Path) -> impl Fn(&str) -> Option<String> {
    let mut interfaces = Vec::new();
    for entry in std::fs::read_dir(net).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let usb = std::fs::canonicalize(entry.path().join("device"))
            .ok()
            .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()));
        if let Some(usb) = usb.filter(|_| interface_name(&name)) {
            interfaces.push((usb, name));
        }
    }
    interfaces.sort();
    move |location| {
        interfaces
            .iter()
            .find(|(usb, _)| crate::serial_port::sysfs_interface(usb, location).is_some())
            .map(|(_, name)| name.clone())
    }
}

#[cfg(not(unix))]
fn lookup() -> impl Fn(&str) -> Option<String> {
    |_| None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_names() {
        assert!(interface_name("en7"));
        assert!(interface_name("en12"));
        assert!(interface_name("usb0") && interface_name("enx0a1b2c3d4e5f") && interface_name("lo0"));
        for bad in ["", "7", "en7 -oX", "en7;x", "-en7", "averyveryverylongname"] {
            assert!(!interface_name(bad), "{bad}");
        }
        assert!(ethernet_name("en7") && ethernet_name("en12"));
        for other in ["en", "disk4", "disk4s1", "lo0", "en7x"] {
            assert!(!ethernet_name(other), "{other}");
        }
    }

    // Fake sysfs trees exercise the same lookup as the Linux host without
    // configuring any real network interfaces or requiring root.
    #[cfg(target_os = "linux")]
    mod linux {
        use super::*;
        use std::fs;
        use std::os::unix::fs::symlink;
        use std::path::PathBuf;

        const TARGET: &str = "001-2.3";
        const OTHER: &str = "001-2.4";
        const RENAMED: &str = "enx020000000001";

        struct Sysfs {
            _root: tempfile::TempDir,
            net: PathBuf,
            devices: PathBuf,
        }

        impl Sysfs {
            fn new() -> Self {
                let root = tempfile::tempdir().unwrap();
                let net = root.path().join("class/net");
                let devices = root.path().join("devices");
                fs::create_dir_all(&net).unwrap();
                fs::create_dir_all(&devices).unwrap();
                Self { _root: root, net, devices }
            }

            fn add(&self, name: &str, device: &str) {
                let interface = self.net.join(name);
                let device = self.devices.join(device);
                fs::create_dir_all(&device).unwrap();
                fs::create_dir(&interface).unwrap();
                symlink(device, interface.join("device")).unwrap();
            }

            fn rename(&self, from: &str, to: &str) {
                fs::rename(self.net.join(from), self.net.join(to)).unwrap();
            }

            fn find(&self, location: &str) -> Option<String> {
                lookup_in(&self.net)(location)
            }
        }

        #[test]
        fn stable_predictable_name_is_found_by_usb_location() {
            let sys = Sysfs::new();
            sys.add(RENAMED, "1-2.3:1.0");
            assert_eq!(sys.find(TARGET).as_deref(), Some(RENAMED));
        }

        #[test]
        fn a_fresh_lookup_finds_the_same_gadget_after_rename() {
            let sys = Sysfs::new();
            sys.add("usb0", "1-2.3:1.0");
            assert_eq!(sys.find(TARGET).as_deref(), Some("usb0"));
            sys.rename("usb0", RENAMED);
            assert_eq!(sys.find(TARGET).as_deref(), Some(RENAMED));
        }

        #[test]
        fn a_fresh_lookup_does_not_follow_a_reused_old_name() {
            let sys = Sysfs::new();
            sys.add("usb0", "1-2.3:1.0");
            assert_eq!(sys.find(TARGET).as_deref(), Some("usb0"));
            sys.rename("usb0", RENAMED);
            sys.add("usb0", "1-2.4:1.0");
            assert_eq!(sys.find(TARGET).as_deref(), Some(RENAMED));
            assert_eq!(sys.find(OTHER).as_deref(), Some("usb0"));
        }

        #[test]
        fn foreign_ports_and_buses_are_not_the_selected_device() {
            let sys = Sysfs::new();
            sys.add("usb1", "1-2.4:1.0");
            sys.add("usb2", "2-2.3:1.0");
            sys.add("eth0", "0000:00:1f.6");
            assert_eq!(sys.find(TARGET), None);
            assert_eq!(sys.find(OTHER).as_deref(), Some("usb1"));
            assert_eq!(sys.find("002-2.3").as_deref(), Some("usb2"));
        }

        #[test]
        fn missing_or_dangling_device_links_are_not_candidates() {
            let sys = Sysfs::new();
            assert_eq!(sys.find(TARGET), None);
            fs::create_dir(sys.net.join("usb0")).unwrap();
            assert_eq!(sys.find(TARGET), None);
            symlink(sys.devices.join("1-2.3:1.0"), sys.net.join("usb0/device")).unwrap();
            assert_eq!(sys.find(TARGET), None);
        }

        #[test]
        fn unplugged_interface_is_absent_from_a_fresh_lookup() {
            let sys = Sysfs::new();
            sys.add("usb0", "1-2.3:1.0");
            assert_eq!(sys.find(TARGET).as_deref(), Some("usb0"));
            fs::remove_dir_all(sys.net.join("usb0")).unwrap();
            assert_eq!(sys.find(TARGET), None);
        }

        #[test]
        fn unsafe_interface_name_is_not_a_candidate() {
            let sys = Sysfs::new();
            sys.add("usb0 -x", "1-2.3:1.0");
            assert_eq!(sys.find(TARGET), None);
        }
    }
}
