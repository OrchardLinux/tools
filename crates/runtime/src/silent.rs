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

/// Since when each port's device has been unlisted, and at which ports
/// a reconnect was tried since usbmuxd last had the device.
#[derive(Default)]
pub struct GivenUp {
    since: BTreeMap<String, Instant>,
    tried: std::collections::BTreeSet<String>,
}

impl GivenUp {
    /// Whether usbmuxd gave up on `device`: unlisted now, and for
    /// [`GIVEN_UP_AFTER`] already. At a port where a reconnect was tried
    /// it stays given up on until usbmuxd lists it again: coming back on
    /// USB after the hub switched its port is no new plugging in, and
    /// gets no new time to be listed (nor a second reconnect).
    pub fn on(&mut self, usb: &dyn Usb, device: &Device, now: Instant) -> bool {
        if device.identity.udid.as_deref().is_some_and(|udid| usb.listed(udid) == Some(true)) {
            self.tried.remove(&device.location);
        }
        if !unlisted(usb, device) {
            self.since.remove(&device.location);
            return false;
        }
        let since = *self.since.entry(device.location.clone()).or_insert(now);
        self.tried.contains(&device.location) || now.duration_since(since) >= GIVEN_UP_AFTER
    }

    /// A reconnect goes out at `port`.
    pub fn tried(&mut self, port: &str) {
        self.tried.insert(port.to_owned());
    }

    /// The reconnect at `port` was not done after all (other work held
    /// the device): nothing was tried there.
    pub fn not_tried(&mut self, port: &str) {
        self.tried.remove(port);
    }

    /// Forgets since when the ports nothing silent is at any more were
    /// unlisted. What was tried there is kept.
    pub fn keep(&mut self, ports: &[&str]) {
        self.since.retain(|port, _| ports.contains(&port.as_str()));
    }

    /// What the flow hears of the silent device of this look
    /// (`Event::Silent`): where it is, and whether usbmuxd gave up on it.
    pub fn seen(&mut self, usb: &dyn Usb, quiet: Option<&Device>, now: Instant) -> Option<orchard_flow::SilentAt> {
        let at = quiet.map(|d| orchard_flow::SilentAt { port: d.location.clone(), product: d.product.clone(), dropped: self.on(usb, d, now) });
        self.keep(&at.iter().map(|at| at.port.as_str()).collect::<Vec<_>>());
        at
    }
}

/// Whether the device at a port may be reconnected by software: it is
/// there, in iOS, usbmuxd doesn't have it, and no other work holds it. One
/// in any other mode, one that is listed (it only has to be unlocked), and
/// one another orchard works on are never touched.
pub fn may_reconnect(usb: &dyn Usb, device: Option<&Device>, held_elsewhere: bool) -> bool {
    !held_elsewhere && device.is_some_and(|device| unlisted(usb, device))
}

/// What becomes of a reconnect the flow asked for.
pub enum Begun {
    /// It goes out: the device, and its lock for as long as it runs.
    Go(Device, crate::held::Lent),
    /// Other work holds the device: nothing is done to it, and why.
    Skip(String),
    /// It is gone, in another mode, or listed by now: nothing to do.
    Nothing,
}

/// Before a reconnect at `port`: the device is looked at again (only one
/// still there in iOS and unlisted), and its lock is taken before
/// anything is switched. Another orchard that works on a device in iOS
/// holds that lock, also where this run never heard of its work.
pub fn begin(usb: &dyn Usb, held: &mut crate::held::Held, port: &str) -> Begun {
    let Some(device) = usb.at(port).filter(|device| may_reconnect(usb, Some(device), false)) else { return Begun::Nothing };
    match held.lend(port) {
        crate::held::Borrowed::Free(lent) => Begun::Go(device, lent),
        crate::held::Borrowed::InUse(who) => Begun::Skip(who),
    }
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

    /// Recheck 1, the driver's half with the flow: a reconnect that
    /// doesn't help goes out once. The port is off for a look, the device
    /// is back on USB and still unlisted: given up on at once, not "just
    /// plugged in", and nothing more is done until usbmuxd has it again.
    #[test]
    fn a_reconnect_that_doesnt_help_goes_out_once() {
        use orchard_flow::{step, App, Effect, Event, Flow, Options};
        let unlisted_usb = Scripted::new(Ok(true), None);
        let listed = Scripted::new(Ok(true), Some(0));
        let mut given_up = GivenUp::default();
        let mut flow = step(App::Installer, Flow { options: Options { reconnects: true, ..Options::default() }, ..Flow::new() }, Event::Started).0;
        let start = Instant::now();
        let mut reconnects = Vec::new();
        let mut told = None;
        // One look of the driver's every half second.
        let mut look = |half_seconds: u64, usb: &Scripted, there: bool, ended: Option<bool>, flow: Flow, given_up: &mut GivenUp| {
            let device = ios("0x11");
            let now = given_up.seen(usb, there.then_some(&device), start + Duration::from_millis(500 * half_seconds));
            let mut flow = flow;
            if now != told {
                told = now.clone();
                let (next, effects) = step(App::Installer, flow, Event::Silent(now));
                flow = next;
                for effect in effects {
                    if let Effect::Reconnect { port } = effect {
                        given_up.tried(&port);
                        reconnects.push(half_seconds);
                    }
                }
            }
            if let Some(back) = ended {
                flow = step(App::Installer, flow, Event::ReconnectEnded { port: "0x11".into(), back }).0;
            }
            flow
        };
        // Unlisted for two seconds: given up on, reconnected.
        for at in 0..=4 {
            flow = look(at, &unlisted_usb, true, None, flow, &mut given_up);
        }
        // The hub has the port off for three looks, then it is back,
        // unlisted; the reconnect ends 20 s later without it in usbmuxd.
        for at in 5..=7 {
            flow = look(at, &unlisted_usb, false, None, flow, &mut given_up);
        }
        for at in 8..=45 {
            flow = look(at, &unlisted_usb, true, (at == 45).then_some(false), flow, &mut given_up);
        }
        assert_eq!(flow.silent.as_ref().map(|s| s.what), Some(orchard_flow::Silent::Replug));
        // A minute more of it, out of sight now and then.
        for at in 46..=170 {
            flow = look(at, &unlisted_usb, at % 20 != 0, None, flow, &mut given_up);
        }
        drop(look);
        assert_eq!(reconnects, [4], "once, when it was given up on");
        // Replugged and listed, then given up on again minutes later: anew.
        let look = |half_seconds: u64, usb: &Scripted, flow: Flow, given_up: &mut GivenUp| {
            let device = ios("0x11");
            let now = given_up.seen(usb, Some(&device), start + Duration::from_millis(500 * half_seconds));
            let (flow, effects) = step(App::Installer, flow, Event::Silent(now));
            effects.iter().filter(|e| matches!(e, Effect::Reconnect { .. })).for_each(|_| given_up.tried("0x11"));
            (flow, effects.iter().any(|e| matches!(e, Effect::Reconnect { .. })))
        };
        let (flow, again) = look(171, &listed, flow, &mut given_up);
        assert!(!again && flow.silent.as_ref().is_some_and(|s| s.what == orchard_flow::Silent::Unlock));
        let (flow, again) = look(172, &unlisted_usb, flow, &mut given_up);
        assert!(!again, "two seconds to be listed, as for one just plugged in");
        let (_, again) = look(176, &unlisted_usb, flow, &mut given_up);
        assert!(again);
    }

    /// Recheck 3. A reconnect takes the device's lock before anything is
    /// switched: one another orchard works on is skipped and nothing is
    /// asked of USB for it; a free one is held for as long as it runs.
    #[test]
    fn a_reconnect_never_goes_out_under_another_orchards_work() {
        use orchard_cache::lock::Lock;
        let dir = std::env::temp_dir().join(format!("orchard-silent-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let usb = Scripted::new(Ok(true), None);
        let mut held = crate::held::Held::in_dir(&dir);
        let other = Lock::acquire_in(&dir, "0x11").unwrap();
        assert!(matches!(begin(&usb, &mut held, "0x11"), Begun::Skip(_)));
        assert!(usb.did.borrow().is_empty(), "nothing was switched or reset");
        drop(other);
        // Free now: it goes out, and no other work gets the device meanwhile.
        let begun = (0..200).find_map(|_| match begin(&usb, &mut held, "0x11") {
            Begun::Go(device, lent) => Some((device, lent)),
            _ => {
                std::thread::sleep(Duration::from_millis(20));
                None
            }
        });
        let (device, lent) = begun.expect("free");
        assert!(Lock::acquire_in(&dir, "0x11").is_err(), "held while the reconnect runs");
        assert_eq!(reconnect(&usb, &device, Duration::from_secs(1)).0, "port switched off and on");
        drop(lent);
        assert!((0..200).any(|_| Lock::acquire_in(&dir, "0x11").is_ok() || {
            std::thread::sleep(Duration::from_millis(20));
            false
        }));
        // Recheck 3 of the third round: a reconnect that was skipped is
        // not "tried". Once the other orchard has let go it is done, and
        // then still only once.
        {
            use orchard_flow::{step, App, Effect, Event, Flow, Options, SilentAt};
            let dir = dir.join("skipped");
            let mut held = crate::held::Held::in_dir(&dir);
            let mut given_up = GivenUp::default();
            let usb = Scripted::new(Ok(true), None);
            let at = || Event::Silent(Some(SilentAt { port: "0x11".into(), product: None, dropped: true }));
            let asks = |flow: Flow, event: Event| {
                let (flow, effects) = step(App::Installer, flow, event);
                (flow, effects.iter().filter(|e| matches!(e, Effect::Reconnect { .. })).count())
            };
            let flow = step(App::Installer, Flow { options: Options { reconnects: true, ..Options::default() }, ..Flow::new() }, Event::Started).0;
            let other = Lock::acquire_in(&dir, "0x11").unwrap();
            let (flow, asked) = asks(flow, at());
            assert_eq!(asked, 1);
            given_up.tried("0x11");
            assert!(matches!(begin(&usb, &mut held, "0x11"), Begun::Skip(_)));
            given_up.not_tried("0x11");
            let (flow, _) = asks(flow, Event::ReconnectSkipped { port: "0x11".into() });
            assert!(flow.silent.is_none() && flow.reconnect_tried.is_empty());
            // While the other holds it the driver tells of no silent device
            // there (the port is left to that work).
            assert_eq!(held.elsewhere().collect::<Vec<_>>(), ["0x11"]);
            let (flow, _) = asks(flow, Event::Silent(None));
            drop(other);
            // Free: told of again, asked for again, and it goes out.
            let (flow, asked) = asks(flow, at());
            assert_eq!(asked, 1);
            given_up.tried("0x11");
            let went = (0..200).any(|_| matches!(begin(&usb, &mut held, "0x11"), Begun::Go(..)) || {
                std::thread::sleep(Duration::from_millis(20));
                false
            });
            assert!(went);
            // It didn't help: not again, however often it is told of.
            let (mut flow, _) = asks(flow, Event::ReconnectEnded { port: "0x11".into(), back: false });
            for _ in 0..5 {
                let (next, asked) = asks(flow, Event::Silent(None));
                assert_eq!(asked, 0);
                let (next, asked) = asks(next, at());
                assert_eq!(asked, 0);
                flow = next;
            }
            assert!(given_up.on(&usb, &ios("0x11"), Instant::now()), "tried: given up on at once");
        }
        // Listed by now, in another mode, or gone: nothing to do, no lock taken.
        let listed = Scripted::new(Ok(true), Some(0));
        assert!(matches!(begin(&listed, &mut held, "0x11"), Begun::Nothing));
        let gone = Scripted { gone: true, ..Scripted::new(Ok(true), None) };
        assert!(matches!(begin(&gone, &mut held, "0x11"), Begun::Nothing));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
