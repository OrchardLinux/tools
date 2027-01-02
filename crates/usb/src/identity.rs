use serde::Serialize;

const APPLE_VID: u16 = 0x05ac;
const M1N1_VID: u16 = 0x1209;
const M1N1_PID: u16 = 0x316d;
const LINUX_FOUNDATION_VID: u16 = 0x1d6b;
const NETCHIP_VID: u16 = 0x0525;
const MEDIATEK_VID: u16 = 0x0e8d;
const SAMSUNG_VID: u16 = 0x04e8;

/// What a device is running, as told by its USB ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Dfu,
    /// iOS or iPadOS is running.
    Normal,
    Recovery,
    Pongo,
    M1n1,
    Linux,
    /// MediaTek's boot ROM in USB download mode.
    Brom,
    /// A MediaTek preloader waiting for a download tool.
    Preloader,
    /// A phone's bootloader in fastboot mode (lk2nd on Qualcomm phones).
    Fastboot,
    /// A Samsung phone's download mode (Odin's protocol, [`crate::odin`]).
    SamsungDownload,
}

impl Mode {
    /// The name used in output, the same as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Dfu => "dfu",
            Mode::Normal => "normal",
            Mode::Recovery => "recovery",
            Mode::Pongo => "pongo",
            Mode::M1n1 => "m1n1",
            Mode::Linux => "linux",
            Mode::Brom => "brom",
            Mode::Preloader => "preloader",
            Mode::Fastboot => "fastboot",
            Mode::SamsungDownload => "samsung-download",
        }
    }

    pub fn from_ids(vendor: u16, product: u16) -> Option<Mode> {
        classify(vendor, product).map(|(mode, _)| mode)
    }
}

/// Which of Orchard's own Linux systems a device runs. Each announces
/// itself with its own product id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum System {
    /// Orchard Recovery.
    Recovery,
    /// A system started in RAM, in its USB session.
    Ram,
    /// A system installed on the device.
    Installed,
    /// The installer.
    Install,
}

impl System {
    /// The name used in output, the same as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            System::Recovery => "recovery",
            System::Ram => "ram",
            System::Installed => "installed",
            System::Install => "install",
        }
    }
}

/// What a device with these USB ids is running. A Linux system is known
/// either by one of Orchard's ids, which also tell which system it is, or by
/// one of the ids the kernel's stock USB gadgets use.
/// Like [`classify`], with the serial: installed systems now present
/// 0x05ac:0x1014 (macOS grants that ID 2400 mA), which real Apple hardware uses
/// too, so it counts as an installed Orchard system only with an Orchard serial
/// (orchard's docs/device-protocol.md, "USB identity").
pub fn classify_with_serial(vendor: u16, product: u16, serial: Option<&str>) -> Option<(Mode, Option<System>)> {
    if (vendor, product) == (APPLE_VID, 0x1014) {
        return serial.filter(|s| orchard_serial(s)).map(|_| (Mode::Linux, Some(System::Installed)));
    }
    classify(vendor, product)
}

/// An Orchard system's serial: `BOARD:<profile>` with `ID:<12 hex>`, or with
/// the legacy `BOOT:<uuid>`.
pub fn orchard_serial(serial: &str) -> bool {
    let mut board = false;
    let mut id = false;
    for field in serial.split_whitespace() {
        match field.split_once(':') {
            Some(("BOARD", v)) if !v.is_empty() => board = true,
            Some(("ID", v)) if v.len() == 12 && v.bytes().all(|b| b.is_ascii_hexdigit()) => id = true,
            Some(("BOOT", v)) if v.len() == 36 && v.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') => id = true,
            _ => {}
        }
    }
    board && id
}

pub fn classify(vendor: u16, product: u16) -> Option<(Mode, Option<System>)> {
    let orchard = |system| Some((Mode::Linux, Some(system)));
    match (vendor, product) {
        (APPLE_VID, 0x1227) => Some((Mode::Dfu, None)),
        (APPLE_VID, 0x1281) => Some((Mode::Recovery, None)),
        // iPhone, iPad and iPod touch running iOS or iPadOS.
        (APPLE_VID, 0x1290..=0x12af) => Some((Mode::Normal, None)),
        (APPLE_VID, 0x4141) => Some((Mode::Pongo, None)),
        (M1N1_VID, M1N1_PID) => Some((Mode::M1n1, None)),
        (MEDIATEK_VID, 0x0003) => Some((Mode::Brom, None)),
        (MEDIATEK_VID, 0x2000) => Some((Mode::Preloader, None)),
        // Google's ids for fastboot: CAF lk and lk2nd keep 0xd00d; U-Boot on
        // MediaTek tablets (amazon-onyx) uses 0x4ee0.
        (0x18d1, 0xd00d | 0x4ee0) => Some((Mode::Fastboot, None)),
        // Samsung's download mode, as Heimdall finds it (BridgeManager.h,
        // kPidGalaxyS2: the id download mode has kept since).
        (SAMSUNG_VID, 0x685d) => Some((Mode::SamsungDownload, None)),
        (APPLE_VID, 0x4142) => orchard(System::Recovery),
        (APPLE_VID, 0x4144) => orchard(System::Ram),
        (APPLE_VID, 0x4145) => orchard(System::Installed),
        (APPLE_VID, 0x4146) => orchard(System::Install),
        // The Linux Foundation's gadget ids (0x0001 to 0x0003 are the
        // host's own root hubs) and NetChip's, which the older gadgets use.
        (LINUX_FOUNDATION_VID, 0x0101..=0x0106) => Some((Mode::Linux, None)),
        (NETCHIP_VID, 0xa4a0..=0xa4ac) => Some((Mode::Linux, None)),
        _ => None,
    }
}

/// Fields from the boot ROM or iBoot serial string, e.g.
/// `CPID:8010 BDID:0C ECID:0011223344556677 SRTG:[iBoot-2696.0.0.1.33]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub chip: Option<String>,
    /// The board number (BDID), which tells boards with the same chip apart.
    pub board_id: Option<String>,
    pub ecid: Option<String>,
    pub iboot: Option<String>,
    /// The marker a boot ROM exploit leaves (`PWND`), which names the tool.
    pub pwned: Option<String>,
    /// The device's serial number (`SRNM`), as it is written.
    pub serial_number: Option<String>,
    /// The UDID iOS or iPadOS reports as its USB serial number.
    pub udid: Option<String>,
    /// The board an Orchard system names in its serial (`BOARD:j71b`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    /// An Orchard system's id for the unit it runs on: 12 hex digits made
    /// from the unit's serial number, which itself is never shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

impl Identity {
    /// From the serial number of a device in normal mode: its UDID. A12 and
    /// later chips' UDIDs are `CCCCCCCC-EEEEEEEEEEEEEEEE`, chip and ECID;
    /// older ones are a hash and tell nothing more. On USB the newer form
    /// comes without its hyphen (24 characters); usbmuxd and lockdown know
    /// the device by the form with it.
    pub fn from_udid(serial: &str) -> Identity {
        let mut udid = serial.trim().to_ascii_lowercase();
        if udid.len() == 24 && udid.bytes().all(|b| b.is_ascii_hexdigit()) {
            udid.insert(8, '-');
        }
        let mut id = Identity::default();
        if !(udid.len() == 25 || udid.len() == 40) || !udid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return id;
        }
        if let Some((chip, ecid)) = udid.split_once('-') {
            if chip.len() == 8 && ecid.len() == 16 {
                id.chip = Some(chip.trim_start_matches('0').to_owned());
                id.ecid = Some(ecid.to_owned());
            }
        }
        id.udid = Some(udid);
        id
    }

    /// An Orchard system's id for the unit (`ID:` in its serial): 12 hex
    /// digits made from the unit's serial number, the same for every system
    /// on it. None for other devices.
    pub fn unit(serial: &str) -> Option<String> {
        serial.split_whitespace().find_map(|field| {
            let value = field.strip_prefix("ID:")?;
            (value.len() == 12 && value.bytes().all(|b| b.is_ascii_hexdigit())).then(|| value.to_ascii_lowercase())
        })
    }

    /// The unit id of a device whose USB serial is its hardware serial
    /// number, as m1n1 gives it: the same 12 hex digits an Orchard system on
    /// the unit puts in its `ID:` (`sha256("orchard-" + serial)`, see
    /// orchard's boot/session/usb-identity), so the serial itself is never
    /// shown. None for anything that is not a plain serial number.
    pub fn unit_of_serial_number(serial: &str) -> Option<String> {
        use sha2::{Digest, Sha256};
        let serial = serial.trim();
        if !(8..=20).contains(&serial.len()) || !serial.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let digest = Sha256::digest(format!("orchard-{serial}").as_bytes());
        Some(digest.iter().take(6).map(|b| format!("{b:02x}")).collect())
    }

    /// m1n1's serial: the unit's serial number, then (on Orchard's m1n1)
    /// `ECID:<hex>` as iBoot writes it. Only the unit's id is kept of the
    /// serial number.
    pub fn from_m1n1(serial: &str) -> Identity {
        let mut fields = serial.split_whitespace();
        let unit = fields.next().and_then(Identity::unit_of_serial_number);
        let ecid = fields.find_map(|f| f.strip_prefix("ECID:")).filter(|e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_hexdigit()));
        Identity { unit, ecid: ecid.map(str::to_ascii_lowercase), ..Identity::default() }
    }

    pub fn parse(serial: &str) -> Identity {
        let mut id = Identity::default();
        for field in serial.split_whitespace() {
            let Some((key, value)) = field.split_once(':') else {
                continue;
            };
            let value = value.trim_matches(|c| c == '[' || c == ']');
            if key == "SRNM" {
                let plain = value.bytes().all(|b| b.is_ascii_alphanumeric());
                if plain && (1..=32).contains(&value.len()) {
                    id.serial_number = Some(value.to_owned());
                }
                continue;
            }
            let value = value.to_ascii_lowercase();
            match key {
                "CPID" => id.chip = Some(value),
                "BDID" => id.board_id = Some(value),
                "ECID" => id.ecid = Some(value),
                "SRTG" => id.iboot = Some(value),
                "PWND" => id.pwned = Some(value),
                "BOARD" => id.board = Some(value),
                "ID" if value.len() == 12 && value.bytes().all(|b| b.is_ascii_hexdigit()) => id.unit = Some(value),
                _ => {}
            }
        }
        id
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn m1n1s_serial_gives_the_unit_and_its_ecid() {
        let id = Identity::from_m1n1("C39ABCDEFG12 ECID:1A2B3C4D5E");
        assert_eq!(id.unit.as_deref(), Some("0895c8107f0a"));
        assert_eq!(id.ecid.as_deref(), Some("1a2b3c4d5e"));
        let upstream = Identity::from_m1n1("C39ABCDEFG12");
        assert_eq!((upstream.unit.as_deref(), upstream.ecid), (Some("0895c8107f0a"), None));
    }

    #[test]
    fn m1n1s_serial_number_gives_the_units_orchard_id() {
        // printf 'orchard-%s' C39ABCDEFG12 | sha256sum | cut -c1-12
        assert_eq!(Identity::unit_of_serial_number("C39ABCDEFG12").as_deref(), Some("0895c8107f0a"));
        assert_eq!(Identity::unit_of_serial_number("BOARD:n42 ID:0123456789ab"), None);
        assert_eq!(Identity::unit_of_serial_number("P-0"), None);
    }

    use super::*;

    #[test]
    fn normal_mode_udids() {
        assert_eq!(classify(0x05ac, 0x12ab), Some((Mode::Normal, None)));
        let new = Identity::from_udid("00008020-001A2B3C4D5E6F7A");
        assert_eq!((new.chip.as_deref(), new.ecid.as_deref()), (Some("8020"), Some("001a2b3c4d5e6f7a")));
        // As the device's USB serial number has it: no hyphen.
        let usb = Identity::from_udid("00008020001A2B3C4D5E6F7A");
        assert_eq!((usb.ecid.as_deref(), usb.udid.as_deref()), (Some("001a2b3c4d5e6f7a"), Some("00008020-001a2b3c4d5e6f7a")));
        let old = Identity::from_udid("0123456789abcdef0123456789abcdef01234567");
        assert_eq!((old.ecid, old.udid.as_deref()), (None, Some("0123456789abcdef0123456789abcdef01234567")));
        assert_eq!(Identity::from_udid("not a udid").udid, None);
    }

    #[test]
    fn modes() {
        assert_eq!(Mode::from_ids(0x05ac, 0x1227), Some(Mode::Dfu));
        assert_eq!(Mode::from_ids(0x1209, 0x316d), Some(Mode::M1n1));
        assert_eq!(Mode::from_ids(0x05ac, 0x12a8), Some(Mode::Normal));
        assert_eq!(Mode::from_ids(0x05ac, 0x12b0), None);
        assert_eq!(Mode::from_ids(0x18d1, 0xd00d), Some(Mode::Fastboot));
        assert_eq!(Mode::from_ids(0x18d1, 0x4ee0), Some(Mode::Fastboot));
    }

    #[test]
    fn installed_systems_on_the_charging_id_need_an_orchard_serial() {
        // As orchard's tests/test_identity.py.
        let installed = Some((Mode::Linux, Some(System::Installed)));
        assert_eq!(classify_with_serial(0x05ac, 0x1014, Some("BOARD:j71b ID:0123456789ab")), installed);
        assert_eq!(classify_with_serial(0x05ac, 0x1014, Some("BOOT:11111111-1111-4111-8111-111111111111 BOARD:j71b")), installed);
        assert_eq!(classify_with_serial(0x05ac, 0x1014, Some("DWH12345678")), None);
        assert_eq!(classify_with_serial(0x05ac, 0x1014, Some("BOARD:j71b")), None);
        assert_eq!(classify_with_serial(0x05ac, 0x1014, None), None);
        assert_eq!(classify_with_serial(0x05ac, 0x4145, Some("BOARD:j71b ID:0123456789ab")), installed);
    }

    #[test]
    fn linux_systems() {
        assert_eq!(
            classify(0x05ac, 0x4142),
            Some((Mode::Linux, Some(System::Recovery)))
        );
        assert_eq!(
            classify(0x05ac, 0x4145),
            Some((Mode::Linux, Some(System::Installed)))
        );
        // Stock gadgets are Linux without a system; a root hub is not.
        assert_eq!(classify(0x1d6b, 0x0104), Some((Mode::Linux, None)));
        assert_eq!(classify(0x0525, 0xa4a7), Some((Mode::Linux, None)));
        assert_eq!(classify(0x1d6b, 0x0002), None);
        for s in [
            System::Recovery,
            System::Ram,
            System::Installed,
            System::Install,
        ] {
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
    }

    #[test]
    fn output_name_matches_json() {
        for m in [
            Mode::Dfu,
            Mode::Recovery,
            Mode::Pongo,
            Mode::M1n1,
            Mode::Linux,
        ] {
            assert_eq!(serde_json::to_value(m).unwrap(), m.as_str());
        }
    }

    #[test]
    fn serial_string() {
        let id = Identity::parse(
            "CPID:8010 CPRV:11 BDID:0C ECID:0011223344556677 SRTG:[iBoot-2696.0.0.1.33]",
        );
        assert_eq!(id.chip.as_deref(), Some("8010"));
        assert_eq!(id.board_id.as_deref(), Some("0c"));
        assert_eq!(id.ecid.as_deref(), Some("0011223344556677"));
        assert_eq!(id.iboot.as_deref(), Some("iboot-2696.0.0.1.33"));
        assert_eq!(id.pwned, None);
        assert_eq!(id.serial_number, None);
        let pwned = Identity::parse("CPID:8942 BDID:00 SRTG:[iBoot-1145.3] PWND:[checkm8]");
        assert_eq!(pwned.pwned.as_deref(), Some("checkm8"));
        // The serial number keeps its spelling; one that is not plain
        // letters and digits is not taken.
        let named = Identity::parse("CPID:8942 SRNM:[F4KxY12ZAB] ECID:00000000000000B2");
        assert_eq!(named.serial_number.as_deref(), Some("F4KxY12ZAB"));
        assert_eq!(Identity::parse("SRNM:[a/b]").serial_number, None);
        assert_eq!(Identity::parse("SRNM:[]").serial_number, None);
    }
}
