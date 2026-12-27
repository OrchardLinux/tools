//! The USB side: finding devices that run iOS, choosing the configuration
//! with the usbmux interface, and its bulk pipes as a [`Transport`].
//!
//! What usbmuxd's usb.c does, and devices expect:
//! - devices running iOS are Apple's (0x05ac) products 0x1290 to 0x12bf;
//! - their usbmux interface is vendor-specific: class 0xff, subclass 0xfe,
//!   protocol 2, with one bulk OUT and one bulk IN endpoint;
//! - the device starts in configuration 1 (no usbmux interface); the host
//!   picks the highest configuration that has one, after taking the
//!   kernel's drivers off the current configuration's interfaces;
//! - a packet whose length is a multiple of the OUT endpoint's packet size
//!   is followed by a zero-length packet, which ends the transfer for the
//!   device.
use crate::mux::Transport;
use nusb::descriptors::TransferType;
use nusb::transfer::{Buffer, Bulk, In, Out};
use nusb::MaybeFuture;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub const APPLE: u16 = 0x05ac;
pub const PRODUCTS: std::ops::RangeInclusive<u16> = 0x1290..=0x12bf;
const CLASS: u8 = 0xff;
const SUBCLASS: u8 = 0xfe;
const PROTOCOL: u8 = 2;
/// Transfers kept waiting for the device's packets.
const READS: usize = 3;

/// Whether these ids are a device running iOS.
pub fn is_ios(vendor: u16, product: u16) -> bool {
    vendor == APPLE && PRODUCTS.contains(&product)
}

/// The UDID usbmuxd and lockdown use for this USB serial number: the newer
/// 24-digit ones get a dash after the eighth digit (usbmuxd's usb.c), the
/// older 40-digit ones stay as they are.
pub fn udid(serial: &str) -> String {
    if serial.len() == 24 && serial.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("{}-{}", &serial[..8], &serial[8..])
    } else {
        serial.to_owned()
    }
}

/// A device running iOS on USB.
#[derive(Debug, Clone)]
pub struct Found {
    pub info: nusb::DeviceInfo,
    pub udid: String,
    pub product: u16,
    /// Its directory in sysfs (Linux): where its interfaces' drivers show.
    pub sysfs: Option<PathBuf>,
}

/// The devices running iOS on USB now.
pub fn find() -> io::Result<Vec<Found>> {
    Ok(nusb::list_devices()
        .wait()?
        .filter(|i| is_ios(i.vendor_id(), i.product_id()))
        .filter_map(|info| {
            let udid = udid(info.serial_number()?);
            #[cfg(target_os = "linux")]
            let sysfs = Some(info.sysfs_path().to_owned());
            #[cfg(not(target_os = "linux"))]
            let sysfs = None;
            Some(Found { udid, product: info.product_id(), sysfs, info })
        })
        .collect())
}

/// The usbmux interface of one configuration: (interface, OUT, IN).
type Pipes = (u8, u8, u8);
/// An interface as described: number, class, subclass, protocol, and its
/// endpoints (address, whether bulk).
type Described = (u8, u8, u8, u8, Vec<(u8, bool)>);

/// Configurations with a usbmux interface, highest first, with its pipes.
fn candidates(configs: &[(u8, Vec<Described>)]) -> Vec<(u8, Pipes)> {
    let mut out: Vec<(u8, Pipes)> = configs
        .iter()
        .filter_map(|(value, interfaces)| {
            interfaces.iter().find_map(|(number, class, subclass, protocol, endpoints)| {
                if (*class, *subclass, *protocol) != (CLASS, SUBCLASS, PROTOCOL) || endpoints.len() != 2 {
                    return None;
                }
                let out = endpoints.iter().find(|(addr, bulk)| *bulk && addr & 0x80 == 0)?.0;
                let inp = endpoints.iter().find(|(addr, bulk)| *bulk && addr & 0x80 != 0)?.0;
                Some((*value, (*number, out, inp)))
            })
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.0));
    out
}

/// The bulk pipes of a device's usbmux interface.
pub struct UsbTransport {
    _device: nusb::Device,
    _interface: nusb::Interface,
    output: Mutex<nusb::Endpoint<Bulk, Out>>,
    input: Mutex<nusb::Endpoint<Bulk, In>>,
    packet: usize,
}

impl UsbTransport {
    /// Opens the device, switches it to the configuration with the usbmux
    /// interface if it isn't in it, and claims that interface.
    pub fn open(found: &Found) -> io::Result<UsbTransport> {
        let device = found.info.open().wait()?;
        let configs: Vec<_> = device
            .configurations()
            .map(|c| {
                let interfaces = c
                    .interface_alt_settings()
                    .filter(|i| i.alternate_setting() == 0)
                    .map(|i| {
                        let eps = i.endpoints().map(|e| (e.address(), e.transfer_type() == TransferType::Bulk)).collect();
                        (i.interface_number(), i.class(), i.subclass(), i.protocol(), eps)
                    })
                    .collect();
                (c.configuration_value(), interfaces)
            })
            .collect();
        let (value, (number, out, inp)) = candidates(&configs)
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "the device has no usbmux interface"))?;
        let current = device.active_configuration().ok().map(|c| c.configuration_value());
        if current != Some(value) {
            if let (Ok(c), Some(sysfs)) = (device.active_configuration(), &found.sysfs) {
                for i in c.interfaces() {
                    // Kernel drivers only: an interface usbfs holds is
                    // another program's claim, left alone (the
                    // configuration change then fails, and says so).
                    let n = i.interface_number();
                    if detachable(driver(sysfs, c.configuration_value(), n).as_deref()) {
                        let _ = device.detach_kernel_driver(n);
                    }
                }
            }
            device.set_configuration(value).wait()?;
        }
        let interface = device.detach_and_claim_interface(number).wait()?;
        let mut output = interface.endpoint::<Bulk, Out>(out)?;
        let mut input = interface.endpoint::<Bulk, In>(inp)?;
        // iOS as the host: pipes of a session before this one keep their
        // state on the device, which then takes no packet (0xe00002ed).
        if cfg!(target_os = "ios") && current == Some(value) {
            for cleared in [output.clear_halt().wait(), input.clear_halt().wait()] {
                if let Err(e) = cleared {
                    eprintln!("usbmux: starting the device's pipes over: {e}");
                }
            }
        }
        let packet = output.max_packet_size().max(1);
        Ok(UsbTransport { _device: device, _interface: interface, output: Mutex::new(output), input: Mutex::new(input), packet })
    }
}

/// Resets the device (iOS as the host only): it comes back as new. Whether
/// that was done.
pub fn reset(found: &Found) -> bool {
    if !cfg!(target_os = "ios") {
        return false;
    }
    let done = found.info.open().wait().and_then(|d| d.reset().wait());
    if let Err(e) = &done {
        eprintln!("usbmux: resetting {}: {e}", found.udid);
    }
    // Time to come back before it is looked for.
    std::thread::sleep(Duration::from_secs(1));
    done.is_ok()
}

/// The driver bound to interface `number` of configuration `config` of the
/// device at `sysfs` (its `<device>:<config>.<interface>/driver` link).
fn driver(sysfs: &Path, config: u8, number: u8) -> Option<String> {
    let name = sysfs.file_name()?.to_str()?;
    let link = std::fs::read_link(sysfs.join(format!("{name}:{config}.{number}")).join("driver")).ok()?;
    link.file_name()?.to_str().map(str::to_owned)
}

/// Whether an interface with this driver is the kernel's to take off:
/// usbfs is a program's claim, none is nothing to do.
fn detachable(driver: Option<&str>) -> bool {
    driver.is_some_and(|d| d != "usbfs")
}

/// One transfer out, waiting as long as the device takes: no timeout ends
/// the session (usbmuxd has none), a stall is said every 5 s.
fn transfer(out: &mut nusb::Endpoint<Bulk, Out>, data: Vec<u8>) -> io::Result<()> {
    out.submit(Buffer::from(data));
    let mut waited = 0;
    loop {
        match out.wait_next_complete(Duration::from_secs(5)) {
            Some(done) => return done.status.map_err(io::Error::from),
            None => {
                waited += 5;
                eprintln!("usbmux: the device hasn't taken a packet for {waited} s");
            }
        }
    }
}

impl Transport for UsbTransport {
    fn send(&self, packet: &[u8]) -> io::Result<()> {
        let mut out = self.output.lock().unwrap_or_else(|e| e.into_inner());
        transfer(&mut out, packet.to_vec())?;
        if packet.len().is_multiple_of(self.packet) {
            transfer(&mut out, Vec::new())?;
        }
        Ok(())
    }

    fn receive(&self) -> io::Result<Vec<u8>> {
        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        while input.pending() < READS {
            input.submit(Buffer::new(crate::wire::MRU));
        }
        match input.wait_next_complete(Duration::from_millis(500)) {
            None => Ok(Vec::new()),
            Some(done) => {
                done.status.map_err(io::Error::from)?;
                Ok(done.buffer[..done.actual_len].to_vec())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios_products_are_the_12xx_range() {
        assert!(is_ios(0x05ac, 0x12a8) && is_ios(0x05ac, 0x1290) && is_ios(0x05ac, 0x12bf));
        assert!(!is_ios(0x05ac, 0x1227), "DFU");
        assert!(!is_ios(0x05ac, 0x1281), "recovery");
        assert!(!is_ios(0x1234, 0x12a8));
    }

    #[cfg(unix)]
    #[test]
    fn only_kernel_drivers_are_taken_off() {
        let dir = tempfile::tempdir().unwrap();
        let dev = dir.path().join("1-2");
        for (iface, drv) in [("1-2:1.0", Some("usbfs")), ("1-2:1.1", Some("ipheth")), ("1-2:1.2", None)] {
            std::fs::create_dir_all(dev.join(iface)).unwrap();
            if let Some(d) = drv {
                std::os::unix::fs::symlink(format!("../../../bus/usb/drivers/{d}"), dev.join(iface).join("driver")).unwrap();
            }
        }
        assert_eq!(driver(&dev, 1, 0).as_deref(), Some("usbfs"));
        assert_eq!(driver(&dev, 1, 1).as_deref(), Some("ipheth"));
        assert_eq!(driver(&dev, 1, 2), None);
        assert!(!detachable(driver(&dev, 1, 0).as_deref()), "another program's claim");
        assert!(detachable(driver(&dev, 1, 1).as_deref()));
        assert!(!detachable(driver(&dev, 1, 2).as_deref()));
        assert!(!detachable(driver(&dev, 2, 0).as_deref()), "no such interface");
    }

    #[test]
    fn newer_udids_get_their_dash() {
        assert_eq!(udid("00008020001234560A12802E"), "00008020-001234560A12802E");
        assert_eq!(udid("0123456789abcdef0123456789abcdef01234567"), "0123456789abcdef0123456789abcdef01234567");
    }

    #[test]
    fn the_highest_configuration_with_usbmux_wins() {
        let ptp = (0u8, 6u8, 1u8, 1u8, vec![(0x81, true), (0x02, true), (0x83, false)]);
        let mux = |n: u8, out: u8, inp: u8| (n, 0xffu8, 0xfeu8, 2u8, vec![(inp, true), (out, true)]);
        let configs = vec![
            (1, vec![ptp.clone()]),
            (3, vec![ptp.clone(), mux(1, 0x04, 0x85)]),
            (4, vec![ptp.clone(), mux(1, 0x04, 0x85), (2, 0xff, 0xfd, 1, vec![(0x86, true), (0x05, true)])]),
            (2, vec![ptp.clone(), mux(1, 0x04, 0x85)]),
        ];
        // Endpoints in either order, as usbmuxd accepts.
        assert_eq!(candidates(&configs).first(), Some(&(4, (1, 0x04, 0x85))));
        assert_eq!(candidates(&configs).len(), 3);
        assert!(candidates(&[(1, vec![ptp])]).is_empty());
    }
}
