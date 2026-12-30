//! A device in iOS that doesn't say which one it is, as one that was
//! locked when it was plugged in: whether this computer's usbmuxd gave up
//! on it, and its reconnect by software, so that nobody has to unplug it
//! (its hub switches the port off and on, or the device is reset where no
//! hub can). The flow decides when (`orchard_flow::Event::Silent`,
//! `Effect::Reconnect`); what is done on USB is here, behind [`Usb`], so
//! that it is tested without a device.
use orchard_usb::{Device, Mode};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long usbmuxd must have been without a device before it counts as
/// given up on: one that was just plugged in gets the time to be listed.
pub const GIVEN_UP_AFTER: Duration = Duration::from_secs(2);
/// How long a device may take to be on USB and in usbmuxd again after its
/// reconnect: a hub can take ten seconds.
pub const BACK_WITHIN: Duration = Duration::from_secs(20);
/// How often that is looked for.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// What a reconnect needs of USB and usbmuxd.
pub trait Usb {
    /// Whether usbmuxd has the device with this UDID; None: usbmuxd
    /// doesn't answer.
    fn listed(&self, udid: &str) -> Option<bool>;
    /// The device at this port now.
    fn at(&self, port: &str) -> Option<Device>;
    /// Switches the port off and on; false where no hub can.
    fn replug(&self, port: &str) -> Result<bool, String>;
    /// A USB reset of the device.
    fn reset(&self, device: &Device) -> Result<(), String>;
    fn pause(&self, long: Duration);
}

/// This computer's USB and usbmuxd.
pub struct Host;

impl Usb for Host {
    fn listed(&self, udid: &str) -> Option<bool> {
        let plain = |udid: &str| udid.replace('-', "").to_ascii_lowercase();
        let all = crate::usbmux::devices(std::path::Path::new(crate::usbmux::SOCKET)).ok()?;
        Some(all.iter().any(|d| d.usb && plain(&d.udid) == plain(udid)))
    }
    fn at(&self, port: &str) -> Option<Device> {
        orchard_usb::list().unwrap_or_default().into_iter().find(|d| d.location == port)
    }
    fn replug(&self, port: &str) -> Result<bool, String> {
        orchard_usb::replug(port).map_err(|e| e.to_string())
    }
    fn reset(&self, device: &Device) -> Result<(), String> {
        orchard_usb::reset_device(device).map_err(|e| e.to_string())
    }
    fn pause(&self, long: Duration) {
        std::thread::sleep(long);
    }
}

/// Whether usbmuxd answers and doesn't have `device`, which is on USB in
/// iOS. Not one this Mac still holds back until Allow, and not where
/// usbmuxd itself is silent (that is another matter, and said as such).
pub fn unlisted(usb: &dyn Usb, device: &Device) -> bool {
    if device.mode != Mode::Normal || device.approval_pending {
        return false;
    }
    device.identity.udid.as_deref().is_some_and(|udid| usb.listed(udid) == Some(false))
}

/// Since when each port's device has been unlisted.
#[derive(Default)]
pub struct GivenUp(BTreeMap<String, Instant>);

impl GivenUp {
    /// Whether usbmuxd gave up on `device`: unlisted now, and for
    /// [`GIVEN_UP_AFTER`] already.
    pub fn on(&mut self, usb: &dyn Usb, device: &Device, now: Instant) -> bool {
        if !unlisted(usb, device) {
            self.0.remove(&device.location);
            return false;
        }
        now.duration_since(*self.0.entry(device.location.clone()).or_insert(now)) >= GIVEN_UP_AFTER
    }

    /// Forgets the ports nothing silent is at any more.
    pub fn keep(&mut self, ports: &[&str]) {
        self.0.retain(|port, _| ports.contains(&port.as_str()));
    }
}

/// Whether the device at a port may be reconnected by software: it is
/// there, in iOS, usbmuxd doesn't have it, and no other work holds it. One
/// in any other mode, one that is listed (it only has to be unlocked), and
/// one another orchard works on are never touched.
pub fn may_reconnect(usb: &dyn Usb, device: Option<&Device>, held_elsewhere: bool) -> bool {
    !held_elsewhere && device.is_some_and(|device| unlisted(usb, device))
}

/// Replugs `device` without a hand on the cable: its hub switches the port
/// off and on, or it is reset where no hub can (never both). What was
/// done, for the log, and whether it is back: in another mode, or in
/// usbmuxd again, within `most`.
pub fn reconnect(usb: &dyn Usb, device: &Device, most: Duration) -> (String, bool) {
    let how = match usb.replug(&device.location) {
        Ok(true) => "port switched off and on".to_owned(),
        Ok(false) => match usb.reset(device) {
            Ok(()) => "reset".to_owned(),
            Err(e) => format!("reset: {e}"),
        },
        Err(e) => format!("port: {e}"),
    };
    let mut waited = Duration::ZERO;
    let back = loop {
        usb.pause(LOOK_EVERY);
        waited += LOOK_EVERY;
        if usb.at(&device.location).is_some_and(|now| now.mode != Mode::Normal || !unlisted(usb, &now)) {
            break true;
        }
        if waited > most {
            break false;
        }
    };
    (how, back)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// USB and usbmuxd as a script: what was asked of it, and when the
    /// device is in usbmuxd again.
    struct Scripted {
        hub: Result<bool, String>,
        reset: Result<(), String>,
        /// Listed again after this many looks; None: never.
        listed_after: Option<u32>,
        looks: Cell<u32>,
        mode: Cell<Mode>,
        gone: bool,
        muxd_silent: bool,
        did: RefCell<Vec<String>>,
        slept: Cell<Duration>,
    }

    impl Scripted {
        fn new(hub: Result<bool, String>, listed_after: Option<u32>) -> Scripted {
            Scripted { hub, reset: Ok(()), listed_after, looks: Cell::new(0), mode: Cell::new(Mode::Normal), gone: false, muxd_silent: false, did: RefCell::default(), slept: Cell::default() }
        }
    }

    fn ios(port: &str) -> Device {
        Device { mode: Mode::Normal, system: None, location: port.into(), address: 1, product: Some("iPhone".into()), identity: orchard_usb::Identity { udid: Some("00008030-AB".into()), ..Default::default() }, approval_pending: false }
    }

    impl Usb for Scripted {
        fn listed(&self, _udid: &str) -> Option<bool> {
            if self.muxd_silent {
                return None;
            }
            Some(self.listed_after.is_some_and(|after| self.looks.get() >= after))
        }
        fn at(&self, port: &str) -> Option<Device> {
            self.looks.set(self.looks.get() + 1);
            (!self.gone).then(|| Device { mode: self.mode.get(), ..ios(port) })
        }
        fn replug(&self, port: &str) -> Result<bool, String> {
            self.did.borrow_mut().push(format!("replug {port}"));
            self.hub.clone()
        }
        fn reset(&self, device: &Device) -> Result<(), String> {
            self.did.borrow_mut().push(format!("reset {}", device.location));
            self.reset.clone()
        }
        fn pause(&self, long: Duration) {
            self.slept.set(self.slept.get() + long);
        }
    }

    /// The order as it was: the hub's port first; a reset only where no
    /// hub can; then up to twenty seconds for it to be back.
    #[test]
    fn the_port_is_switched_first_and_the_device_reset_only_where_no_hub_can() {
        // A hub that can: off and on, no reset, back after three looks.
        let usb = Scripted::new(Ok(true), Some(3));
        assert_eq!(reconnect(&usb, &ios("0x11"), BACK_WITHIN), ("port switched off and on".into(), true));
        assert_eq!(*usb.did.borrow(), ["replug 0x11"]);
        assert_eq!(usb.slept.get(), Duration::from_millis(1500));
        // No hub in between: the reset, once.
        let usb = Scripted::new(Ok(false), Some(1));
        assert_eq!(reconnect(&usb, &ios("0x11"), BACK_WITHIN), ("reset".into(), true));
        assert_eq!(*usb.did.borrow(), ["replug 0x11", "reset 0x11"]);
        // The hub failed: said, and no reset on top of it.
        let usb = Scripted::new(Err("no access".into()), Some(1));
        assert_eq!(reconnect(&usb, &ios("0x11"), BACK_WITHIN).0, "port: no access");
        assert_eq!(*usb.did.borrow(), ["replug 0x11"]);
        // Not back within twenty seconds: given up, nothing tried twice.
        let usb = Scripted::new(Ok(true), None);
        assert_eq!(reconnect(&usb, &ios("0x11"), BACK_WITHIN), ("port switched off and on".into(), false));
        assert_eq!(*usb.did.borrow(), ["replug 0x11"]);
        assert!(usb.slept.get() > BACK_WITHIN && usb.slept.get() <= BACK_WITHIN + Duration::from_secs(1));
        // Back in another mode (it was restarted meanwhile) counts as back.
        let usb = Scripted::new(Ok(true), None);
        usb.mode.set(Mode::Recovery);
        assert!(reconnect(&usb, &ios("0x11"), BACK_WITHIN).1);
    }

    /// Only a device in iOS that usbmuxd doesn't have, and nobody else's.
    #[test]
    fn only_a_silent_device_of_nobody_elses_is_reconnected() {
        let unlisted_usb = Scripted::new(Ok(true), None);
        assert!(may_reconnect(&unlisted_usb, Some(&ios("0x11")), false));
        assert!(!may_reconnect(&unlisted_usb, Some(&ios("0x11")), true), "another orchard holds it");
        assert!(!may_reconnect(&unlisted_usb, None, false), "it left");
        for mode in [Mode::Dfu, Mode::Recovery, Mode::Pongo, Mode::M1n1] {
            assert!(!may_reconnect(&unlisted_usb, Some(&Device { mode, ..ios("0x11") }), false), "{mode:?}");
        }
        assert!(!may_reconnect(&unlisted_usb, Some(&Device { approval_pending: true, ..ios("0x11") }), false), "this Mac holds it back until Allow");
        assert!(!may_reconnect(&unlisted_usb, Some(&Device { identity: Default::default(), ..ios("0x11") }), false), "it tells no UDID");
        // usbmuxd has it: it answers, or only has to be unlocked.
        let listed = Scripted::new(Ok(true), Some(0));
        assert!(!may_reconnect(&listed, Some(&ios("0x11")), false));
        // usbmuxd itself doesn't answer: that is its matter, not the device's.
        let silent = Scripted { muxd_silent: true, ..Scripted::new(Ok(true), None) };
        assert!(!may_reconnect(&silent, Some(&ios("0x11")), false));
    }

    /// Given up on: unlisted now and two seconds ago, not one just plugged in.
    #[test]
    fn a_device_is_given_up_on_after_two_seconds_unlisted() {
        let usb = Scripted::new(Ok(true), None);
        let mut given_up = GivenUp::default();
        let start = Instant::now();
        assert!(!given_up.on(&usb, &ios("0x11"), start));
        assert!(!given_up.on(&usb, &ios("0x11"), start + Duration::from_millis(1900)));
        assert!(given_up.on(&usb, &ios("0x11"), start + GIVEN_UP_AFTER));
        // Listed in between: counted anew.
        let listed = Scripted::new(Ok(true), Some(0));
        assert!(!given_up.on(&listed, &ios("0x11"), start + Duration::from_secs(3)));
        assert!(!given_up.on(&usb, &ios("0x11"), start + Duration::from_secs(4)));
        assert!(given_up.on(&usb, &ios("0x11"), start + Duration::from_secs(6)));
        // Another port has its own count; a port left is forgotten.
        assert!(!given_up.on(&usb, &ios("0x22"), start + Duration::from_secs(6)));
        given_up.keep(&["0x22"]);
        assert!(!given_up.on(&usb, &ios("0x11"), start + Duration::from_secs(7)));
    }
}
