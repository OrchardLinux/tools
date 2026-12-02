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
pub fn list() -> Result<Vec<Device>, Error> {
    // WSL: Windows hands each of the device's USB identities over first.
    crate::wsl::prepare();
    if let Some(why) = unavailable() {
        return Err(Fault::new(crate::Kind::Unsupported, why).during("listing USB devices"));
    }
    let mut found: Vec<Device> = nusb::list_devices()
        .wait()
        .map_err(Fault::from)
        .during("listing USB devices")?
        .filter_map(|info| {
            let (mode, system) = classify_with_serial(info.vendor_id(), info.product_id(), info.serial_number())?;
            Some(Device {
                mode,
                system,
                location: location(&info),
                address: info.device_address(),
                product: info.product_string().map(str::to_owned),
                identity: match (mode, info.serial_number()) {
                    (Mode::Normal, Some(serial)) => Identity::from_udid(serial),
                    // m1n1 gives the unit's serial number; only its id is kept.
                    (Mode::M1n1, Some(serial)) => Identity { unit: Identity::unit_of_serial_number(serial), ..Identity::default() },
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

/// How many connected devices are in a known mode, without reading them.
pub(crate) fn count() -> usize {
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
    use super::{sysfs_name, without_usb};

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
