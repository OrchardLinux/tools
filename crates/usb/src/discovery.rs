use crate::error::{During, Fault};
use crate::identity::classify_with_serial;
use crate::{Error, Identity, Mode, System};
use nusb::MaybeFuture;
use serde::Serialize;

/// A connected device in a known mode. Nothing has been opened yet.
#[derive(Debug, Clone, Serialize)]
pub struct Device {
    pub mode: Mode,
    /// Which of Orchard's Linux systems, when the device announces one.
    pub system: Option<System>,
    /// The physical port: IOKit location id on macOS, bus and port chain on
    /// Linux. Valid only while the device stays plugged in.
    pub location: String,
    /// The USB address assigned at enumeration (devnum on Linux).
    #[serde(skip)]
    pub address: u8,
    /// The product name the device gives itself.
    pub product: Option<String>,
    #[serde(flatten)]
    pub identity: Identity,
    /// macOS holds the device back until someone clicks Allow on its
    /// accessory prompt: it is listed, but can't be opened yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approval_pending: bool,
}

/// Lists devices. The host implementation uses USB; tests supply their own.
pub trait Discovery {
    fn list(&mut self) -> Result<Vec<Device>, Error>;
}

/// The real USB host.
pub struct Host;

impl Discovery for Host {
    fn list(&mut self) -> Result<Vec<Device>, Error> {
        list()
    }
}

/// Every connected device in a known mode, sorted by location.
#[track_caller]
pub fn list() -> Result<Vec<Device>, Error> {
    crate::guard::refuse("listing USB devices")?;
    // WSL: Windows hands each of the device's USB identities over first.
    crate::wsl::prepare();
    if let Some(why) = unavailable() {
        return Err(Fault::new(crate::Kind::Unsupported, why).during("listing USB devices"));
    }
    let all: Vec<nusb::DeviceInfo> = nusb::list_devices().wait().map_err(Fault::from).during("listing USB devices")?.collect();
    // Each device's product string by its place, for one that has none of
    // its own (below).
    let products: Vec<(String, Option<&str>)> = all.iter().map(|i| (location(i), i.product_string())).collect();
    let mut found: Vec<Device> = all
        .iter()
        .filter_map(|info| {
            let (mode, system) = classify_with_serial(info.vendor_id(), info.product_id(), info.serial_number())?;
            Some(Device {
                mode,
                system,
                location: location(&info),
                address: info.device_address(),
                // Linux reads the device's own sysfs file: nothing inherited there.
                product: match cfg!(target_os = "macos") {
                    true => own_product(info.product_string(), &location(info), &products),
                    false => info.product_string().map(str::to_owned),
                },
                identity: match (mode, info.serial_number()) {
                    (Mode::Normal, Some(serial)) => Identity::from_udid(serial),
                    (Mode::M1n1, Some(serial)) => Identity::from_m1n1(serial),
                    (_, serial) => serial.map(Identity::parse).unwrap_or_default(),
                },
                approval_pending: false,
            })
        })
        .collect();
    #[cfg(target_os = "macos")]
    for held in crate::serial_port::registry::read().map(|r| crate::serial_port::registry::held_back(&r)).unwrap_or_default() {
        if !found.iter().any(|d| d.location == held.location) {
            found.push(held);
        }
    }
    found.sort_by(|a, b| a.location.cmp(&b.location));
    Ok(found)
}

/// A device's own product string. On macOS nusb looks the property up
/// through the device's parents too (IORegistryEntrySearchCFProperty with
/// kIORegistryIterateParents, nusb's macos_iokit/enumeration.rs): a device
/// that names no product of its own (MediaTek's boot ROM) got its hub's,
/// "USB2.0 Hub". The same string as the device's parent's is the parent's.
fn own_product(product: Option<&str>, at: &str, listed: &[(String, Option<&str>)]) -> Option<String> {
    let product = product?;
    let parent = parent_location(at);
    let inherited = parent.is_some_and(|parent| listed.iter().any(|(l, p)| *l == parent && *p == Some(product)));
    (!inherited).then(|| product.to_owned())
}

/// The place of the hub a device hangs off. macOS: its locationID with the
/// last port's nibble cleared (0x130000 is port 3 of the hub at 0x100000);
/// Linux: the sysfs name without its last port (1-2.3 of 1-2). None at a
/// root port.
fn parent_location(at: &str) -> Option<String> {
    if let Some(hex) = at.strip_prefix("0x") {
        let id = u32::from_str_radix(hex, 16).ok()?;
        let ports = id & 0x00ff_ffff;
        let last = (0..6).find(|n| (ports >> (n * 4)) & 0xf != 0)?;
        let parent = id & !(0xf << (last * 4));
        // A root port's parent is the controller, no device.
        return (parent & 0x00ff_ffff != 0).then(|| format!("0x{parent:x}"));
    }
    let (bus, chain) = at.split_once('-')?;
    let (up, _) = chain.rsplit_once('.')?;
    Some(format!("{bus}-{up}"))
}

/// Whether macOS holds a device back until Allow is clicked.
pub fn holds_back() -> bool {
    cfg!(target_os = "macos") && list().unwrap_or_default().iter().any(|d| d.approval_pending)
}

/// How many connected devices are in a known mode, without reading them.
pub(crate) fn count() -> usize {
    if crate::guard::sealed() {
        return 0;
    }
    nusb::list_devices().wait().map_or(0, |all| all.filter(|i| classify_with_serial(i.vendor_id(), i.product_id(), i.serial_number()).is_some()).count())
}

/// Why this computer shows no USB devices to any program, if it doesn't.
pub fn unavailable() -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let version = std::fs::read_to_string("/proc/version").unwrap_or_default();
    without_usb(std::path::Path::new("/sys/bus/usb/devices").exists(), &version)
}

/// On Linux: the kernel lists USB devices in /sys/bus/usb/devices. WSL has
/// none until Windows hands it one.
fn without_usb(listed: bool, kernel_version: &str) -> Option<String> {
    if listed {
        return None;
    }
    let version = kernel_version.to_ascii_lowercase();
    Some(if version.contains("microsoft") || version.contains("wsl") {
        "this is WSL, which sees no USB device until Windows hands it one: run orchard setup usbipd"
            .into()
    } else {
        "this Linux system has no USB support running: /sys/bus/usb/devices is missing".into()
    })
}

#[cfg(test)]
mod tests {
    use super::{own_product, parent_location, sysfs_name, without_usb};

    #[test]
    fn a_device_without_a_product_of_its_own_has_none() {
        assert_eq!(parent_location("0x130000").as_deref(), Some("0x100000"));
        assert_eq!(parent_location("0x14320000").as_deref(), Some("0x14300000"));
        assert_eq!(parent_location("0x100000"), None, "a root port");
        assert_eq!(parent_location("1-2.3").as_deref(), Some("1-2"));
        assert_eq!(parent_location("1-2"), None);
        // The Fire TV Stick's boot ROM on the VIA hub's port 3.
        let listed = [("0x100000".to_owned(), Some("USB2.0 Hub")), ("0x130000".to_owned(), Some("USB2.0 Hub"))];
        assert_eq!(own_product(Some("USB2.0 Hub"), "0x130000", &listed), None);
        assert_eq!(own_product(Some("MT65xx Preloader"), "0x130000", &listed).as_deref(), Some("MT65xx Preloader"));
        assert_eq!(own_product(Some("USB2.0 Hub"), "0x100000", &listed).as_deref(), Some("USB2.0 Hub"), "the hub's own");
        assert_eq!(own_product(None, "0x130000", &listed), None);
    }

    #[test]
    fn a_location_is_the_sysfs_device_name() {
        assert_eq!(sysfs_name("003", &[1]), "3-1");
        assert_eq!(sysfs_name("001", &[2, 3]), "1-2.3");
        assert_eq!(sysfs_name("12", &[4]), "12-4");
    }

    #[test]
    fn a_system_without_usb_says_why() {
        assert_eq!(without_usb(true, "Linux version 6.6 microsoft-standard-WSL2"), None);
        assert!(without_usb(false, "Linux version 6.6.87.2-microsoft-standard-WSL2")
            .unwrap()
            .contains("orchard setup usbipd"));
        assert!(without_usb(false, "Linux version 6.12 (gcc)").unwrap().contains("no USB support"));
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn location(info: &nusb::DeviceInfo) -> String {
    format!("0x{:x}", info.location_id())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn location(info: &nusb::DeviceInfo) -> String {
    sysfs_name(info.bus_id(), info.port_chain())
}

/// The device's name in `/sys/bus/usb/devices` (`3-1.2`): the bus number
/// without the leading zeros nusb gives it (`003`), so the port's controls
/// are found under it.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn sysfs_name(bus: &str, chain: &[u8]) -> String {
    let bus = bus.parse::<u32>().map_or_else(|_| bus.to_owned(), |n| n.to_string());
    let chain: Vec<String> = chain.iter().map(u8::to_string).collect();
    format!("{bus}-{}", chain.join("."))
}
