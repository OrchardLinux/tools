//! The host's serial port for a CDC serial function of a device.
//!
//! macOS and Linux bind their own driver to a CDC serial function and offer
//! it as a serial port; macOS does not let another program claim the
//! interface. So the stream goes through that port, found by the device's
//! USB location and the function's interface numbers.
use crate::error::{Fault, Kind};
use crate::wire::Serial;
use crate::{Device, Mode};
use std::path::PathBuf;
use std::time::Duration;

/// A CDC serial function: its control and its data interface. macOS hangs
/// the port below the data interface, Linux below the control interface.
pub(crate) type Function = [u8; 2];

/// Opens the serial port of `function` on the device at `device.location`.
///
/// After m1n1 or Linux re-enumerates on USB, the host takes a moment to
/// bind its own CDC driver and publish the port (macOS through its IOKit
/// registry, Linux through /sys): a lookup that runs at once usually comes
/// too early. Look again for a few seconds before giving up.
#[cfg(unix)]
pub(crate) fn open(device: &Device, function: Function) -> Result<Tty, Fault> {
    let mut path = None;
    for attempt in 0..PORT_ATTEMPTS {
        path = find(&device.location, Some(function))?;
        if path.is_some() || attempt + 1 == PORT_ATTEMPTS {
            break;
        }
        std::thread::sleep(port_delay(attempt));
    }
    let path = path.ok_or_else(|| {
        let waited: Duration = (0..PORT_ATTEMPTS - 1).map(port_delay).sum();
        Fault::new(
            Kind::Disconnected,
            format!(
                "no serial port for the device at {} after {:.1} s",
                device.location,
                waited.as_secs_f64()
            ),
        )
    })?;
    crate::error::denied_a_while(|| Tty::open(&path)).map_err(|mut fault| {
        // Busy: another program has the port (on Linux often ModemManager).
        if fault.kind == Kind::Busy {
            let holders: Vec<String> = crate::holders::file_holders(&path).into_iter().map(|(pid, name)| format!("{name} (pid {pid})")).collect();
            fault.detail = match holders.is_empty() {
                false => format!("{}; open in {}", fault.detail, holders.join(", ")),
                true => format!("{}; held by a program of another account (`sudo lsof {}` names it)", fault.detail, path.display()),
            };
        }
        fault
    })
}

/// How often `open` looks for the port.
#[cfg(unix)]
const PORT_ATTEMPTS: u64 = 50;

/// The pause after look `attempt` (from 0): a gentle ramp from 20 ms to
/// 100 ms, since the port usually appears within the first 100 ms.
#[cfg(unix)]
fn port_delay(attempt: u64) -> Duration {
    Duration::from_millis(20 + 10 * attempt.min(8))
}

#[cfg(not(unix))]
pub(crate) fn open(_device: &Device, _function: Function) -> Result<Tty, Fault> {
    Err(Fault::new(
        Kind::Other,
        "serial ports are only supported on macOS and Linux",
    ))
}

/// The serial port to open for each device, in the order given: the console
/// of a device running Linux (its first serial function) and m1n1's proxy.
/// None for a device without one, and when the host cannot tell.
pub fn serial_ports(devices: &[Device]) -> Vec<Option<PathBuf>> {
    // Some(function) for a device that has a port to look for.
    let wanted = |device: &Device| match device.mode {
        Mode::M1n1 => Some(Some(crate::m1n1::FUNCTION)),
        Mode::Linux => Some(None),
        _ => None,
    };
    if !devices.iter().any(|d| wanted(d).is_some()) {
        return vec![None; devices.len()];
    }
    let lookup = lookup();
    devices
        .iter()
        .map(|d| wanted(d).and_then(|function| lookup(&d.location, function)))
        .collect()
}

/// Finds ports from one reading of the host's devices.
#[cfg(target_vendor = "apple")]
fn lookup() -> impl Fn(&str, Option<Function>) -> Option<PathBuf> {
    let registry = registry::read_or_say();
    move |location, function| find_in(registry.as_ref()?, location, function).ok().flatten()
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn lookup() -> impl Fn(&str, Option<Function>) -> Option<PathBuf> {
    |location, function| find(location, function).ok().flatten()
}

#[cfg(not(unix))]
fn lookup() -> impl Fn(&str, Option<Function>) -> Option<PathBuf> {
    |_, _| None
}

#[cfg(not(unix))]
pub(crate) struct Tty;

#[cfg(not(unix))]
impl Serial for Tty {
    fn read(&mut self, _data: &mut [u8], _timeout: Duration) -> Result<usize, Fault> {
        unreachable!("no serial port can be opened on this host")
    }
    fn write(&mut self, _data: &[u8], _timeout: Duration) -> Result<(), Fault> {
        unreachable!("no serial port can be opened on this host")
    }
}

/// The port of `function`, or with None the device's first port.
#[cfg(target_vendor = "apple")]
fn find(location: &str, function: Option<Function>) -> Result<Option<PathBuf>, Fault> {
    find_in(&registry::read()?, location, function)
}

#[cfg(target_vendor = "apple")]
fn find_in(registry: &plist::Value, location: &str, function: Option<Function>) -> Result<Option<PathBuf>, Fault> {
    let location = location
        .strip_prefix("0x")
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .ok_or_else(|| Fault::invalid(format!("{location} is not a USB location")))?;
    registry::port(registry, location, function)
}

/// The port of `function`, or with None the device's first port.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn find(location: &str, function: Option<Function>) -> Result<Option<PathBuf>, Fault> {
    let mut found = Vec::new();
    let io = |e: std::io::Error| Fault::new(Kind::Other, format!("/sys/class/tty: {e}"));
    for entry in std::fs::read_dir("/sys/class/tty").map_err(io)? {
        let name = entry.map_err(io)?.file_name();
        // The tty's `device` link ends in the USB interface it belongs to.
        let Ok(interface) = std::fs::canonicalize(
            std::path::Path::new("/sys/class/tty")
                .join(&name)
                .join("device"),
        ) else {
            continue;
        };
        let interface = interface
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|i| sysfs_interface(i, location));
        if let Some(interface) = interface.filter(|i| function.is_none_or(|f| f.contains(i))) {
            found.push((interface, std::path::Path::new("/dev").join(name)));
        }
    }
    found.sort();
    Ok(found.into_iter().next().map(|(_, path)| path))
}

/// The interface number in a sysfs interface name such as `1-2.3:1.0` (bus,
/// port chain, configuration, interface), when it is on the device at
/// `location`, which discovery writes as `001-2.3`.
#[cfg_attr(target_vendor = "apple", allow(dead_code))]
pub(crate) fn sysfs_interface(name: &str, location: &str) -> Option<u8> {
    let (device, interface) = name.split_once(':')?;
    let (_configuration, interface) = interface.split_once('.')?;
    let (bus, chain) = device.split_once('-')?;
    let (wanted_bus, wanted_chain) = location.split_once('-')?;
    let same = bus.parse::<u32>().ok()? == wanted_bus.parse::<u32>().ok()? && chain == wanted_chain;
    same.then(|| interface.parse().ok())?
}

/// Finding the port in the macOS I/O registry, as `ioreg` prints it.
#[cfg(target_vendor = "apple")]
pub(crate) mod registry {
    use super::*;
    use plist::Value;
    #[cfg(target_os = "macos")]
    use std::io::Read;
    #[cfg(target_os = "macos")]
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    use std::time::Instant;

    /// `ioreg` answers in well under a second; a hung one must not hang us.
    #[cfg(target_os = "macos")]
    const LIMIT: Duration = Duration::from_secs(10);

    /// All USB devices with everything below them, as a property list.
    /// [`read`], with a failure said once into the log: a registry that
    /// can't be read otherwise looks like "no port".
    pub fn read_or_say() -> Option<Value> {
        static SAID: std::sync::Once = std::sync::Once::new();
        read().map_err(|e| SAID.call_once(|| eprintln!("usb: the USB registry could not be read, so no serial port or network link can be found: {}", e.detail))).ok()
    }

    /// An iPhone as the host: iOS has no `ioreg`, the registry is the same.
    #[cfg(not(target_os = "macos"))]
    pub fn read() -> Result<Value, Fault> {
        crate::io_registry::services(c"IOUSBHostDevice")
            .map_err(|code| Fault::new(Kind::Other, format!("the I/O registry could not be read (0x{code:08x})")))
    }

    #[cfg(target_os = "macos")]
    pub fn read() -> Result<Value, Fault> {
        let failed = |why: String| Fault::new(Kind::Other, format!("ioreg: {why}"));
        let mut child = Command::new("/usr/sbin/ioreg")
            .args(["-a", "-l", "-r", "-c", "IOUSBHostDevice"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| failed(e.to_string()))?;
        let mut stdout = child.stdout.take().expect("stdout is piped");
        let reader = std::thread::spawn(move || {
            let mut text = Vec::new();
            stdout.read_to_end(&mut text).map(|_| text)
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait().map_err(|e| failed(e.to_string()))? {
                Some(status) => break status,
                None if started.elapsed() > LIMIT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Fault::new(Kind::Timeout, "ioreg did not finish"));
                }
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        let text = reader
            .join()
            .expect("reader does not panic")
            .map_err(|e| failed(e.to_string()))?;
        if !status.success() {
            return Err(failed(status.to_string()));
        }
        // With no USB device at all, ioreg prints nothing.
        if text.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        Value::from_reader_xml(std::io::Cursor::new(text)).map_err(|e| failed(e.to_string()))
    }

    fn children(node: &Value) -> &[Value] {
        node.as_dictionary()
            .and_then(|d| d.get("IORegistryEntryChildren"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn integer(node: &Value, key: &str) -> Option<u64> {
        node.as_dictionary()?.get(key)?.as_unsigned_integer()
    }

    fn string<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
        node.as_dictionary()?.get(key)?.as_string()
    }

    /// Collects the serial ports below `node`, each with the number of the
    /// USB interface it hangs under.
    fn ports(node: &Value, inherited: Option<u64>, found: &mut Vec<(u64, PathBuf)>) {
        let interface = integer(node, "bInterfaceNumber").or(inherited);
        if string(node, "IOObjectClass") == Some("IOSerialBSDClient") {
            if let (Some(interface), Some(path)) = (interface, string(node, "IOCalloutDevice")) {
                found.push((interface, path.into()));
            }
        }
        for child in children(node) {
            ports(child, interface, found);
        }
    }

    fn devices(node: &Value, location: u64, found: &mut Vec<(u64, PathBuf)>) {
        if string(node, "IOObjectClass") == Some("IOUSBHostDevice")
            && integer(node, "locationID") == Some(location)
        {
            ports(node, None, found);
            return;
        }
        for child in children(node) {
            devices(child, location, found);
        }
    }

    /// Devices macOS holds back until its accessory prompt is answered
    /// (`UsbEnumerationState` 2: in the registry, but not matched to a
    /// driver, so no program can open them). Only modes Orchard knows.
    pub fn held_back(registry: &Value) -> Vec<crate::Device> {
        fn walk(node: &Value, found: &mut Vec<crate::Device>) {
            if string(node, "IOObjectClass") == Some("IOUSBHostDevice") && integer(node, "UsbEnumerationState") == Some(2) {
                let vendor = integer(node, "idVendor").and_then(|v| u16::try_from(v).ok());
                let product = integer(node, "idProduct").and_then(|v| u16::try_from(v).ok());
                let serial = string(node, "USB Serial Number").or_else(|| string(node, "kUSBSerialNumberString"));
                if let (Some(vendor), Some(product), Some(location)) = (vendor, product, integer(node, "locationID")) {
                    if let Some((mode, system)) = crate::identity::classify_with_serial(vendor, product, serial) {
                        found.push(crate::Device {
                            mode,
                            system,
                            location: format!("0x{location:x}"),
                            address: integer(node, "USB Address").and_then(|a| u8::try_from(a).ok()).unwrap_or(0),
                            product: string(node, "USB Product Name").map(str::to_owned),
                            identity: serial.map(crate::Identity::parse).unwrap_or_default(),
                            approval_pending: true,
                        });
                    }
                }
            }
            for child in children(node) {
                walk(child, found);
            }
        }
        let mut found = Vec::new();
        for root in registry.as_array().map(Vec::as_slice).unwrap_or(&[]) {
            walk(root, &mut found);
        }
        found
    }

    /// The name of the network interface below the device at `location`
    /// (`en7`), as macOS names an Ethernet function's interface.
    pub fn network_interface(registry: &Value, location: u64) -> Option<String> {
        fn below(node: &Value) -> Option<String> {
            let name = string(node, "BSD Name").filter(|name| crate::network::ethernet_name(name));
            name.map(str::to_owned).or_else(|| children(node).iter().find_map(below))
        }
        fn device(node: &Value, location: u64) -> Option<String> {
            if string(node, "IOObjectClass") == Some("IOUSBHostDevice") && integer(node, "locationID") == Some(location) {
                return below(node);
            }
            children(node).iter().find_map(|child| device(child, location))
        }
        registry.as_array()?.iter().find_map(|root| device(root, location))
    }

    /// The port of `function` on the device at `location`; with None, the
    /// port of its lowest interface.
    pub fn port(
        registry: &Value,
        location: u64,
        function: Option<Function>,
    ) -> Result<Option<PathBuf>, Fault> {
        let mut found = Vec::new();
        for root in registry.as_array().map(Vec::as_slice).unwrap_or(&[]) {
            devices(root, location, &mut found);
        }
        if let Some(function) = function {
            found.retain(|(interface, _)| function.iter().any(|f| u64::from(*f) == *interface));
        }
        found.sort();
        found.dedup();
        match (found.len(), function) {
            (0, _) => Ok(None),
            (1, _) | (_, None) => Ok(Some(found.remove(0).1)),
            (n, Some(_)) => Err(Fault::unexpected(format!(
                "{n} serial ports for one USB function"
            ))),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use plist::Dictionary;

        fn serial(interface: u64, path: &str) -> Value {
            let mut client = Dictionary::new();
            client.insert("IOObjectClass".into(), "IOSerialBSDClient".into());
            client.insert("IOCalloutDevice".into(), path.into());
            let mut node = Dictionary::new();
            node.insert("bInterfaceNumber".into(), interface.into());
            node.insert(
                "IORegistryEntryChildren".into(),
                Value::Array(vec![Value::Dictionary(client)]),
            );
            Value::Dictionary(node)
        }

        fn device(location: u64, interfaces: Vec<Value>) -> Value {
            let mut node = Dictionary::new();
            node.insert("IOObjectClass".into(), "IOUSBHostDevice".into());
            node.insert("locationID".into(), location.into());
            node.insert("IORegistryEntryChildren".into(), Value::Array(interfaces));
            Value::Dictionary(node)
        }

        #[test]
        fn picks_the_function_on_the_device_at_the_location() {
            let registry = Value::Array(vec![
                device(
                    0x100000,
                    vec![serial(3, "/dev/cu.console"), serial(1, "/dev/cu.proxy")],
                ),
                device(0x200000, vec![serial(1, "/dev/cu.other")]),
            ]);
            let first = |location| port(&registry, location, None).unwrap();
            assert_eq!(first(0x100000), Some("/dev/cu.proxy".into()));
            assert_eq!(first(0x300000), None);
            let port = |location, function| port(&registry, location, Some(function)).unwrap();
            assert_eq!(port(0x100000, [0, 1]), Some("/dev/cu.proxy".into()));
            assert_eq!(port(0x100000, [2, 3]), Some("/dev/cu.console".into()));
            assert_eq!(port(0x200000, [0, 1]), Some("/dev/cu.other".into()));
            assert_eq!(port(0x200000, [2, 3]), None);
            assert_eq!(port(0x300000, [0, 1]), None);
        }

        #[test]
        fn finds_the_network_interface_of_the_device_at_the_location() {
            let interface = |name: &str| {
                let mut node = Dictionary::new();
                node.insert("IOObjectClass".into(), "IOEthernetInterface".into());
                node.insert("BSD Name".into(), name.into());
                let mut function = Dictionary::new();
                function.insert("bInterfaceNumber".into(), 4u64.into());
                function.insert("IORegistryEntryChildren".into(), Value::Array(vec![Value::Dictionary(node)]));
                Value::Dictionary(function)
            };
            let registry = Value::Array(vec![
                device(0x100000, vec![serial(1, "/dev/cu.console"), interface("en7")]),
                device(0x200000, vec![interface("en8")]),
                device(0x300000, vec![interface("disk4")]),
            ]);
            assert_eq!(network_interface(&registry, 0x100000).as_deref(), Some("en7"));
            assert_eq!(network_interface(&registry, 0x200000).as_deref(), Some("en8"));
            assert_eq!(network_interface(&registry, 0x300000), None);
            assert_eq!(network_interface(&registry, 0x400000), None);
        }

        #[test]
        fn two_ports_for_one_function_is_an_error() {
            let registry = Value::Array(vec![device(
                0x100000,
                vec![serial(1, "/dev/cu.a"), serial(1, "/dev/cu.b")],
            )]);
            assert_eq!(
                port(&registry, 0x100000, Some([0, 1])).unwrap_err().kind,
                Kind::Unexpected
            );
        }
    }
}

/// An open serial port in raw mode.
#[cfg(unix)]
pub(crate) struct Tty(std::fs::File);

#[cfg(unix)]
fn os(what: &str) -> Fault {
    let e = std::io::Error::last_os_error();
    let kind = match e.kind() {
        std::io::ErrorKind::PermissionDenied => Kind::Denied,
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::ResourceBusy => Kind::Busy,
        std::io::ErrorKind::NotFound => Kind::Disconnected,
        _ => match e.raw_os_error() {
            // What a serial port answers once its device is unplugged.
            Some(libc::ENXIO) | Some(libc::EIO) | Some(libc::ENODEV) => Kind::Disconnected,
            _ => Kind::Other,
        },
    };
    Fault::new(kind, format!("{what}: {e}"))
}

#[cfg(unix)]
impl Tty {
    fn open(path: &std::path::Path) -> Result<Tty, Fault> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        let name = path.display().to_string();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| os(&name))?;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is open for the whole block, and `term` is filled by
        // tcgetattr before it is read.
        unsafe {
            // One program per port: two would steal each other's replies.
            if libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) != 0 {
                return Err(os(&name));
            }
            let mut term = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut term) != 0 {
                return Err(os(&name));
            }
            libc::cfmakeraw(&mut term);
            term.c_cflag |= libc::CLOCAL | libc::CREAD;
            // Drop what an earlier user of the port left unread.
            if libc::tcsetattr(fd, libc::TCSANOW, &term) != 0
                || libc::tcflush(fd, libc::TCIOFLUSH) != 0
            {
                return Err(os(&name));
            }
        }
        Ok(Tty(file))
    }

    /// Waits until the port can be read or written.
    fn ready(&self, events: libc::c_short, timeout: Duration) -> Result<(), Fault> {
        use std::os::fd::AsRawFd;
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events,
            revents: 0,
        };
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: `poll` is one valid pollfd, used only during the call.
        match unsafe { libc::poll(&mut poll, 1, ms) } {
            0 => Err(Fault::new(Kind::Timeout, "timed out")),
            n if n < 0 => Err(os("serial port")),
            _ => Ok(()),
        }
    }
}

#[cfg(unix)]
impl Serial for Tty {
    fn read(&mut self, data: &mut [u8], timeout: Duration) -> Result<usize, Fault> {
        use std::io::Read;
        self.ready(libc::POLLIN, timeout)?;
        match self.0.read(data) {
            Ok(0) => Err(Fault::new(Kind::Disconnected, "the serial port closed")),
            Ok(n) => Ok(n),
            Err(_) => Err(os("serial port")),
        }
    }

    fn write(&mut self, mut data: &[u8], timeout: Duration) -> Result<(), Fault> {
        use std::io::Write;
        let deadline = crate::wire::Deadline::after(timeout);
        while !data.is_empty() {
            self.ready(libc::POLLOUT, deadline.left()?)?;
            match self.0.write(data) {
                Ok(0) => return Err(Fault::new(Kind::Disconnected, "the serial port closed")),
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(os("serial port")),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn port_wait_is_a_few_seconds() {
        let waited: Duration = (0..PORT_ATTEMPTS - 1).map(port_delay).sum();
        assert_eq!(waited, Duration::from_millis(4540));
    }

    #[test]
    fn sysfs_names() {
        assert_eq!(sysfs_interface("1-2.3:1.0", "001-2.3"), Some(0));
        assert_eq!(sysfs_interface("1-2.3:1.2", "001-2.3"), Some(2));
        // Another port, another bus, not a USB interface.
        assert_eq!(sysfs_interface("1-2.4:1.0", "001-2.3"), None);
        assert_eq!(sysfs_interface("2-2.3:1.0", "001-2.3"), None);
        assert_eq!(sysfs_interface("ttyS0", "001-2.3"), None);
    }
}
