//! Other Apple devices on USB besides the one being worked on, in any mode.
//!
//! One device shows up as one USB device at a time, whatever it runs (iOS,
//! recovery, DFU, Pongo, m1n1, an Orchard system), so two at once are two
//! devices. A lone device is the target when its ECID says so; without an
//! ECID (iOS before A12, whose UDID is a hash; m1n1; an installed system)
//! when it sits at the target's USB port, which stays the same while the
//! device changes modes on the same cable.
use crate::{Device, Mode};

/// The device being worked on, as far as it is known.
#[derive(Debug, Clone, Copy, Default)]
pub struct Target<'a> {
    pub ecid: Option<&'a str>,
    /// Where it was last seen.
    pub location: Option<&'a str>,
}

/// An ECID in one spelling: lowercase hex without leading zeros.
pub fn ecid_key(ecid: &str) -> String {
    let trimmed = ecid.trim().trim_start_matches("0x").trim_start_matches('0').to_ascii_lowercase();
    if trimmed.is_empty() { "0".into() } else { trimmed }
}

/// The ECIDs (as [`ecid_key`]s) that an ECID a person typed can mean. Orchard
/// prints ECIDs in hex; ideviceinfo prints UniqueChipID in decimal. `0x` or a
/// letter makes it hex; digits alone are read both ways (the two readings of
/// one number never name two devices plugged into one computer).
pub fn ecid_keys(typed: &str) -> Vec<String> {
    let typed = typed.trim();
    let hex = ecid_key(typed);
    let digits = !typed.is_empty() && typed.bytes().all(|b| b.is_ascii_digit());
    let decimal = digits.then(|| typed.parse::<u64>().ok()).flatten().map(|n| format!("{n:x}"));
    match decimal {
        Some(decimal) if decimal != hex => vec![hex, decimal],
        _ => vec![hex],
    }
}

/// Whether a device's own ECID (`known`, hex as the device says it) is the
/// one a person typed, in hex or decimal ([`ecid_keys`]).
pub fn ecid_named(known: &str, typed: &str) -> bool {
    ecid_keys(typed).contains(&ecid_key(known))
}

/// Whether this listed device is an iPhone, iPad or iPod (or one of
/// Orchard's systems on one), not some other USB gadget.
pub fn apple_device(device: &Device) -> bool {
    !(device.mode == Mode::Linux && device.system.is_none())
}

/// The listed Apple devices that aren't `target`. With no target yet, every
/// one of them when there are several.
pub fn others<'a>(listing: &'a [Device], target: Option<Target>) -> Vec<&'a Device> {
    let devices: Vec<&Device> = listing.iter().filter(|d| apple_device(d)).collect();
    let Some(target) = target else {
        return if devices.len() > 1 { devices } else { Vec::new() };
    };
    // With the target named (--ecid, --location), a device elsewhere that
    // runs m1n1 or an Orchard system is no danger and doesn't count:
    // palera1n and checkra1n only take devices in DFU, recovery, Pongo or
    // iOS, and everything of ours follows the target by its port. People
    // who work on several devices keep them plugged in.
    let named = target.ecid.is_some() || target.location.is_some();
    let known_target = |d: &Device| match (d.identity.ecid.as_deref(), target.ecid) {
        (Some(a), Some(b)) => ecid_key(a) == ecid_key(b),
        _ => target.location.is_some_and(|at| d.location == at),
    };
    let devices: Vec<&Device> =
        devices.into_iter().filter(|d| known_target(d) || !(named && matches!(d.mode, Mode::Linux | Mode::M1n1))).collect();
    let lone = devices.len() == 1;
    let is_target = |d: &Device| match (d.identity.ecid.as_deref(), target.ecid) {
        (Some(a), Some(b)) => ecid_key(a) == ecid_key(b),
        _ => match target.location {
            Some(at) => d.location == at,
            // Nothing to tell by: a lone device is taken to be the target.
            None => lone,
        },
    };
    let mut out: Vec<&Device> = devices.iter().copied().filter(|d| !is_target(d)).collect();
    // Two that both pass for the target (no ECID, same port can't happen
    // twice): all but one are others.
    let matching = devices.len() - out.len();
    if matching > 1 {
        out.extend(devices.iter().copied().filter(|d| is_target(d)).skip(1));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Identity, System};

    fn device(mode: Mode, location: &str, ecid: Option<&str>) -> Device {
        Device {
            approval_pending: false,
            mode,
            system: None,
            location: location.into(),
            address: 1,
            product: None,
            identity: Identity { ecid: ecid.map(str::to_owned), ..Identity::default() },
        }
    }

    const ECID: &str = "000011223344556677";
    fn target() -> Option<Target<'static>> {
        Some(Target { ecid: Some("11223344556677"), location: Some("0x1100000") })
    }

    #[test]
    fn a_typed_ecid_is_hex_or_ideviceinfos_decimal() {
        // A made-up ECID: 0x5f6e7d8c9b in hex is 409_875_614_875 in decimal.
        assert!(ecid_named("0000005f6e7d8c9b", "0x5F6E7D8C9B"));
        assert!(ecid_named("0000005f6e7d8c9b", "5f6e7d8c9b"));
        assert!(ecid_named("0000005f6e7d8c9b", "409875614875"), "ideviceinfo's UniqueChipID");
        assert!(ecid_named("409875614875", "409875614875"), "the same digits as hex still match");
        assert!(!ecid_named("0000005f6e7d8c9b", "0x409875614875"), "0x makes it hex only");
        assert_eq!(ecid_keys("0x00ab"), ["ab"]);
        assert_eq!(ecid_keys("12"), ["12", "c"]);
        assert_eq!(ecid_keys("7"), ["7"], "one digit reads the same both ways");
    }

    #[test]
    fn the_target_in_each_of_its_modes_is_alone() {
        for mode in [Mode::Dfu, Mode::Recovery, Mode::Pongo] {
            assert!(others(&[device(mode, "0x1100000", Some(ECID))], target()).is_empty());
        }
        // No ECID (iOS before A12, m1n1): known by its port.
        for mode in [Mode::Normal, Mode::M1n1] {
            assert!(others(&[device(mode, "0x1100000", None)], target()).is_empty());
        }
        let mut install = device(Mode::Linux, "0x1100000", Some("11223344556677"));
        install.system = Some(System::Install);
        assert!(others(&[install], target()).is_empty());
        // Plugged into another port in DFU: its ECID still says it's the one.
        assert!(others(&[device(Mode::Dfu, "0x1400000", Some(ECID))], target()).is_empty());
        // Gone for a moment between modes: nothing else either.
        assert!(others(&[], target()).is_empty());
    }

    #[test]
    fn a_second_device_with_a_hash_udid() {
        // The target in DFU, an iPhone running iOS beside it.
        let listing = [device(Mode::Dfu, "0x1100000", Some(ECID)), device(Mode::Normal, "0x1400000", None)];
        assert_eq!(others(&listing, target()).len(), 1);
        // The target off USB after checkm8, the iPhone alone: not a restart.
        let alone = [device(Mode::Normal, "0x1400000", None)];
        assert_eq!(others(&alone, target()).len(), 1);
    }

    #[test]
    fn a_second_device_with_an_ecid_udid() {
        let alone = [device(Mode::Normal, "0x1100000", Some("99887766554433"))];
        assert_eq!(others(&alone, target()).len(), 1);
    }

    #[test]
    fn before_a_device_is_chosen_two_are_too_many() {
        assert!(others(&[device(Mode::Normal, "a", None)], None).is_empty());
        let two = [device(Mode::Dfu, "a", Some(ECID)), device(Mode::Normal, "b", None)];
        assert_eq!(others(&two, None).len(), 2);
    }

    #[test]
    fn stock_linux_gadgets_dont_count() {
        let listing = [device(Mode::Dfu, "0x1100000", Some(ECID)), device(Mode::Linux, "0x1400000", None)];
        assert!(others(&listing, target()).is_empty());
    }

    #[test]
    fn without_a_known_port_a_lone_device_is_the_target() {
        let t = Some(Target { ecid: Some("11223344556677"), location: None });
        assert!(others(&[device(Mode::Normal, "x", None)], t).is_empty());
        let two = [device(Mode::Normal, "x", None), device(Mode::Recovery, "y", None)];
        assert_eq!(others(&two, t).len(), 2);
    }

    #[test]
    fn with_the_target_named_devices_in_m1n1_or_linux_elsewhere_dont_count() {
        let mut system = device(Mode::Linux, "0x100000", None);
        system.system = Some(crate::System::Installed);
        let listing = [device(Mode::Normal, "x", None), device(Mode::M1n1, "y", None), system];
        let t = Some(Target { ecid: Some("11223344556677"), location: None });
        assert!(others(&listing, t).is_empty());
        // Unnamed, they still count; and one in DFU mode always does.
        assert_eq!(others(&listing, None).len(), 3);
        let dfu = [device(Mode::Normal, "x", None), device(Mode::Dfu, "y", Some("99"))];
        assert_eq!(others(&dfu, t).len(), 2);
    }
}
