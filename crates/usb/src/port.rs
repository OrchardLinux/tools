//! A device's port switched off and on by the hub it hangs on: a replug
//! without a hand on the cable. macOS; on Linux the kernel's own control of
//! the port does it (orchard-runtime's `replug`).
use crate::discovery;
use crate::error::{During, Error, Fault};
use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient};
use nusb::MaybeFuture;
use std::time::Duration;

/// How long the port stays off.
const OFF: Duration = Duration::from_millis(1500);
const ANSWER: Duration = Duration::from_millis(500);
/// The hub class's descriptor and its port feature (USB 2.0, 11.23 and 11.24).
const HUB: u8 = 9;
const HUB_DESCRIPTOR: u16 = 0x2900;
const PORT_POWER: u16 = 8;

/// The hub a macOS location hangs on, and the port there: each hub on the
/// way has one hex digit, the last one is the device's. None right at the
/// computer.
fn hub_of(location: u32) -> Option<(u32, u16)> {
    let shift = (0..24).step_by(4).find(|shift| (location >> shift) & 0xf != 0)?;
    let hub = location & !(0xf << shift);
    (hub & 0x00ff_ffff != 0).then_some((hub, ((location >> shift) & 0xf) as u16))
}

/// Whether the hub with this descriptor switches the power of `port` alone.
fn switches(descriptor: &[u8], port: u16) -> bool {
    matches!(descriptor, [_, _, ports, how, ..] if port >= 1 && port <= u16::from(*ports) && how & 3 == 1)
}

/// Switches the port of the device at `location` off and on again. False
/// where nothing can: no hub in between, or one that can't switch a port by
/// itself. Every other device keeps its connection.
#[track_caller]
pub fn replug(location: &str) -> Result<bool, Error> {
    crate::guard::refuse("switching a USB port")?;
    if !cfg!(target_os = "macos") {
        return Ok(false);
    }
    let Some((hub, port)) = location.strip_prefix("0x").and_then(|l| u32::from_str_radix(l, 16).ok()).and_then(hub_of) else { return Ok(false) };
    let hub = format!("0x{hub:x}");
    let cycle = || -> Result<bool, Fault> {
        let Some(info) = nusb::list_devices().wait()?.find(|d| d.class() == HUB && discovery::location(d) == hub) else { return Ok(false) };
        let device = info.open().wait()?;
        let ask = ControlIn { control_type: ControlType::Class, recipient: Recipient::Device, request: 6, value: HUB_DESCRIPTOR, index: 0, length: 16 };
        if !switches(&device.control_in(ask, ANSWER).wait()?, port) {
            return Ok(false);
        }
        // Clear and set the port's power.
        let power = |request| device.control_out(ControlOut { control_type: ControlType::Class, recipient: Recipient::Other, request, value: PORT_POWER, index: port, data: &[] }, ANSWER).wait();
        let off = power(1);
        std::thread::sleep(OFF);
        // On again whatever happened: a hub can be busy for a moment.
        let mut on = power(3);
        for _ in 0..10 {
            if on.is_ok() {
                break;
            }
            std::thread::sleep(ANSWER);
            on = power(3);
        }
        off?;
        on?;
        Ok(true)
    };
    cycle().during("switching the USB port")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hub_and_its_port_come_from_the_location() {
        assert_eq!(hub_of(0x0113_0000), Some((0x0110_0000, 3)));
        assert_eq!(hub_of(0x0113_4000), Some((0x0113_0000, 4)));
        // Right at the Mac there is no hub.
        assert_eq!(hub_of(0x0010_0000), None);
        assert_eq!(hub_of(0x0200_0000), None);
    }

    #[test]
    fn only_a_hub_that_switches_one_port_is_used() {
        // The CableCreation hub's five ports, switched one by one.
        assert!(switches(&[9, 0x29, 5, 0x09, 0, 50, 0, 0, 0xff], 3));
        assert!(!switches(&[9, 0x29, 5, 0x09, 0, 50, 0, 0, 0xff], 6));
        // All at once, or not at all.
        assert!(!switches(&[9, 0x29, 4, 0x00, 0, 50, 0, 0, 0xff], 3));
        assert!(!switches(&[9, 0x29, 4, 0x02, 0, 50, 0, 0, 0xff], 3));
        assert!(!switches(&[], 1));
    }

    /// `REPLUG=0x1130000 cargo test -p orchard-usb --lib by_itself -- --ignored --nocapture`
    #[test]
    #[ignore = "switches the port of a connected device"]
    fn a_device_is_replugged_by_itself() {
        let at = std::env::var("REPLUG").expect("REPLUG: the device's location");
        assert!(replug(&at).unwrap());
    }
}
