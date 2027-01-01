//! Runs the installer's flow against the real world.
//!
//! So far: USB discovery turned into [`orchard_flow::Event::Attached`] and
//! [`orchard_flow::Event::Detached`]. Discovery only lists devices; nothing is
//! opened or sent. Effects are carried out by executors added one at a time.
pub mod access_checkra1n;
mod adb_key;
pub mod afc;
pub mod split_check;
pub mod access_dopamine;
pub mod mediatek;
pub mod mediatek_emmc;
pub mod zimage;
pub mod lk2nd;
pub mod bench;
pub mod busy;
pub mod chain;
pub mod channel;
pub mod companion;
pub mod companion_asset;
// The scripted demo (--demo): development builds only, never in a release.
#[cfg(debug_assertions)]
pub mod demo;
pub mod disk_file;
pub mod distributions;
pub mod driver;
pub mod exec;
pub mod flags;
pub mod handoff;
pub mod ibss;
pub mod kloader;
pub mod install;
pub mod installed;
pub use orchard_boards::kernel_package;
pub mod launcher;
mod leftovers;
pub mod orchard_tools;
pub mod ssh_config;
pub mod ssh_keys;
pub mod timezone;
pub mod session_log;
pub mod storage_now;
pub mod lockdown;
pub mod overlay;
pub mod proxy_linux;
pub mod pairing;
pub mod ready;
pub mod records;
pub mod ramdisk_access;
pub mod ramdisk_asset;
pub mod recovery_mode;
pub mod usb_access;
mod usb_node;
pub mod helper_app;
mod held;
pub mod usbmux;
pub mod usbmuxd_fix;
pub mod using;
pub mod replug;
pub mod silent;
pub mod resize_app;
pub mod restore_firmware;
pub use orchard_boards::release;
pub mod terminal;
pub mod tools;
mod unit_copy;

use orchard_boards::catalog::{Board, Catalog};
use orchard_flow::{Access, Device, DeviceId, Event, Helper, Model, OsVersion, Routes, Sequence, Start, Support, UsbMode, Version};
use std::collections::BTreeMap;

/// What the flow needs to know about a board, from the catalog.
pub fn describe(catalog: &Catalog, board: &Board, ecid: &str) -> Device {
    // Which boards a start reaches is the boot routes' matter (routes.toml):
    // one without a route is told so when the start is asked for.
    let reachable = catalog.board_chip(board).is_ok();
    let product = board.products.first().map(String::as_str).unwrap_or("");
    let (model, sequence) = match board.maker.as_str() {
        // No buttons: it is started from download mode (Sequence::Cable).
        "amazon" if board.display_name.starts_with("Fire TV Stick") => (Model::FireTvStick, Sequence::Cable),
        // Started from lk2nd's fastboot, which it reaches by itself.
        "samsung" if board.display_name.starts_with("Galaxy") => (Model::Galaxy, Sequence::Cable),
        _ => layout(product),
    };
    Device {
        id: DeviceId(ecid.to_owned()),
        board: board.name.clone(),
        name: board.display_name.clone(),
        model,
        sequence,
        support: match board.status.as_str() {
            _ if !reachable => Support::Unsupported,
            // Older board data still says "experimental" for a supported board.
            "supported" | "experimental" => Support::Supported,
            _ => Support::Unsupported,
        },
        os: OsVersion::Unknown,
        routes: routes_of(catalog, board),
        arm: catalog.chip(board.chip).is_ok_and(|chip| chip.architecture == "arm"),
        a11: catalog.chip(board.chip).is_ok_and(|chip| chip.soc == "t8015"),
        passcode: None,
        whole_device: board.whole_device,
    }
}

/// The routes that fit a board's chip (routes.toml), for the flow's rules:
/// the helpers with their iOS versions, and the ways to start it. Read once
/// per board.
fn routes_of(catalog: &Catalog, board: &Board) -> Routes {
    use orchard_boards::routes::{self, Kind};
    use std::sync::Mutex;
    static READ: Mutex<BTreeMap<String, Routes>> = Mutex::new(BTreeMap::new());
    if let Some(known) = READ.lock().expect("routes lock").get(&board.name) {
        return known.clone();
    }
    let read = || -> Option<Routes> {
        let chip = catalog.board_chip(board).ok()?;
        // Board data older than routes.toml: palera1n, as it was.
        if !routes::present(catalog) {
            let any = vec![(Version(0, 0, 0), None)];
            return Some(Routes { access: vec![Access { named: false, helper: Helper::Palera1n, versions: any }], boot: vec![Start::Palera1n], kdfu: false, from_dfu: false });
        }
        let all = routes::read(catalog).ok()?;
        let version = |v: &routes::Version| Version::parse(&v.to_string());
        let on_chip = |route: &routes::Route| route.fits.iter().filter(|f| f.chips.contains(&chip.soc)).cloned().collect::<Vec<_>>();
        let access = all
            .offers(Kind::Access, &chip, None)
            .into_iter()
            .filter_map(|offer| {
                let helper = match offer.route.name.as_str() {
                    "palera1n" => Helper::Palera1n,
                    "checkra1n" => Helper::Checkra1n,
                    "dopamine" => Helper::Dopamine,
                    "amethyst" => Helper::Amethyst,
                    "ramdisk" => Helper::Ramdisk,
                    _ => return None,
                };
                let fits = on_chip(offer.route);
                if fits.is_empty() {
                    return None;
                }
                // On the 32-bit chips the ramdisk is Apple's restore system
                // as the board's data names it: a board without it has no
                // such route (as the ibss route without its iBoot firmware).
                if helper == Helper::Ramdisk && chip.image_format == "img3" && !board.names_inputs(&["RestoreRamDisk", "RestoreKernelCache"]) {
                    return None;
                }
                let mut versions = Vec::new();
                for fit in &fits {
                    // No versions named: any.
                    if fit.ios.is_empty() {
                        versions.push((Version(0, 0, 0), None));
                    }
                    for range in &fit.ios {
                        versions.push((version(&range.first)?, match &range.last {
                            Some(last) => Some(version(last)?),
                            None => None,
                        }));
                    }
                }
                Some(Access { named: offer.route.asked_only(&chip), helper, versions })
            })
            .collect();
        // In preference order: the chip's default routes first, then those
        // it takes only when asked for (`--palera1n` on a board whose
        // default is ibss), which a start may still name.
        // A route the board's data can't serve (ibss without its iBoot
        // firmware) is not among them.
        let (asked, default): (Vec<_>, Vec<_>) = all
            .offers(Kind::Boot, &chip, None)
            .into_iter()
            .filter(|offer| !offer.route.named && !on_chip(offer.route).is_empty() && offer.route.board_lacks(board).is_none())
            .partition(|offer| offer.route.asked_only(&chip));
        let boot = default
            .into_iter()
            .chain(asked)
            .filter_map(|offer| match offer.route.name.as_str() {
                "palera1n" => Some(Start::Palera1n),
                "checkra1n" => Some(Start::Checkra1n),
                "ibss" => Some(Start::Ibss),
                _ => None,
            })
            .collect();
        // Entered from its own jailbroken iOS (kloader), where the board says so.
        let kdfu = board.entries.iter().any(|e| e == "kdfu");
        Some(Routes { access, boot, kdfu, from_dfu: false })
    };
    let routes = read().unwrap_or_default();
    READ.lock().expect("routes lock").insert(board.name.clone(), routes.clone());
    routes
}

/// The drawing and DFU sequence for an Apple product type, by its family and
/// generation. iPads have a Home button up to iPad12,x except the iPad8,x Pros; iPhone 7
/// (iPhone9,x) uses Volume Down + Side; iPhone 8 and X (iPhone10,x) the
/// volume sequence, and the X has no Home button.
pub fn layout(product: &str) -> (Model, Sequence) {
    let generation = |prefix: &str| {
        product.strip_prefix(prefix)?.split(',').next()?.parse::<u32>().ok()
    };
    if let Some(g) = generation("iPhone") {
        return match (g, product) {
            // iPhone SE (2nd and 3rd generation): the last with a Home button.
            (_, "iPhone12,8" | "iPhone14,6") => (Model::IphoneHome, Sequence::VolumeSequence),
            (_, "iPhone10,3" | "iPhone10,6") | (11.., _) => (Model::IphoneNoHome, Sequence::VolumeSequence),
            (10, _) => (Model::IphoneHome, Sequence::VolumeSequence),
            (9, _) => (Model::IphoneHome, Sequence::VolumeDownSide),
            _ => (Model::IphoneHome, Sequence::HomePower),
        };
    }
    // iPod touch (iPod5,1 to iPod9,1): a Home button and Top, like the iPads with one.
    if generation("iPod").is_some() {
        return (Model::Ipod, Sequence::HomePower);
    }
    // Apple TV: no buttons on the box. The Apple TV 4K (1st generation,
    // AppleTV6,2: devices/j105a) reaches USB only through a cable at its
    // hidden diagnostics port, which brings it back in DFU mode after a
    // restart from recovery mode; the Apple TV HD (AppleTV5,3: devices/j42d)
    // enters DFU mode with Menu and Play/Pause held on the Siri Remote.
    if product == "AppleTV6,2" {
        return (Model::AppleTvCable, Sequence::Cable);
    }
    if generation("AppleTV").is_some() {
        return (Model::AppleTvRemote, Sequence::MenuPlayPause);
    }
    // iPads without a Home button: the 2018 and 2020 iPad Pros (iPad8,x) and every iPad from iPad13,x on
    // (iPad Air 4 and later, iPad mini 6, iPad 10). They enter DFU with the volume sequence and Top.
    match generation("iPad") {
        Some(8 | 13..) => (Model::IpadNoHome, Sequence::VolumeSequence),
        _ => (Model::IpadHome, Sequence::HomePower),
    }
}

/// The one device a run is for, named by the person: its ECID, the USB port
/// it is at, its board (`--device`), or more of them. Other connected
/// devices are outside this run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Only {
    pub ecid: Option<String>,
    pub location: Option<String>,
    pub board: Option<String>,
}

impl Only {
    /// Whether a device of `board` (None: not known yet) may be the named
    /// one: any where no board is named.
    pub fn board_is(&self, board: Option<&str>) -> bool {
        self.board.as_deref().is_none_or(|wanted| board.is_some_and(|b| b.eq_ignore_ascii_case(wanted)))
    }

    pub(crate) fn at_requested_port(&self, usb: &orchard_usb::Device) -> bool {
        self.location.as_deref().is_none_or(|location| usb.location == location)
    }

    /// Whether a listed device is the named one; `ecid` is what is known of
    /// its ECID. A device that has not told its ECID yet is not it yet.
    pub fn is(&self, usb: &orchard_usb::Device, ecid: Option<&str>) -> bool {
        let named = match self.ecid.as_deref() {
            // Typed in hex, or in decimal as ideviceinfo prints it.
            Some(wanted) => ecid.is_some_and(|known| orchard_usb::ecid_named(known, wanted)),
            None => true,
        };
        self.at_requested_port(usb) && named
    }
}

/// A device as discovery saw it, before the flow hears about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub device: Device,
    pub mode: UsbMode,
}

/// Identifies a listed USB device: its mode and the board its chip and board
/// numbers name (DFU, recovery mode and Pongo say them). Modes the flow does
/// not track yet, and devices without an ECID, are left out.
pub fn identify(catalog: &Catalog, usb: &orchard_usb::Device) -> Option<Seen> {
    // MediaTek's boot ROM names its chip and unit only when asked; the board
    // follows from the chip where the data has one board on it.
    if matches!(usb.mode, orchard_usb::Mode::Brom | orchard_usb::Mode::Preloader) {
        let unit = mediatek::unit(usb)?;
        let device = match mediatek::boards(catalog, unit.chip).as_slice() {
            [board] => describe(catalog, board, &unit.id),
            several => unknown(&unit.id, &match several {
                [] => format!("Unknown device (MediaTek chip {:#x})", unit.chip),
                _ => format!("A device with MediaTek's {:#x}: {}", unit.chip, several.iter().map(|b| b.display_name.as_str()).collect::<Vec<_>>().join(" or ")),
            }),
        };
        return Some(Seen { device, mode: UsbMode::PwnedDfu });
    }
    // A phone in lk2nd's fastboot names its board by device tree compatible
    // and its unit by serial number, when asked.
    if usb.mode == orchard_usb::Mode::Fastboot {
        let unit = lk2nd::unit(usb)?;
        let device = match catalog.board_reported(&unit.compatible) {
            Ok(board) => describe(catalog, &board, &unit.id),
            Err(_) => unknown(&unit.id, &format!("Unknown phone ({})", unit.compatible)),
        };
        return Some(Seen {
            device,
            mode: UsbMode::PwnedDfu,
        });
    }
    let id = &usb.identity;
    let ecid = &ecid_key(id.ecid.as_deref()?);
    let chip = u32::from_str_radix(id.chip.as_deref()?, 16).ok()?;
    let board = u32::from_str_radix(id.board_id.as_deref()?, 16).ok()?;
    let found = catalog.board_for(chip, board);
    // A board entered through kDFU (its own jailbroken iOS runs a patched
    // iBSS) has no PWND mark, but its loader takes ours: as pwned DFU.
    let kdfu = matches!(&found, Ok(b) if b.entries.iter().any(|e| e == "kdfu"));
    let mode = match usb.mode {
        // The boot ROM says when something entered it already.
        orchard_usb::Mode::Dfu if usb.identity.pwned.is_some() || kdfu => UsbMode::PwnedDfu,
        orchard_usb::Mode::Dfu => UsbMode::Dfu,
        orchard_usb::Mode::Recovery => UsbMode::Recovery,
        // PongoOS names the device as the boot ROM does (CPID, BDID, ECID):
        // one left there by an earlier start is known by its own ECID, with
        // nothing kept on this computer (tools#164).
        orchard_usb::Mode::Pongo => UsbMode::Pongo,
        // m1n1 names its chip and board only once they were read from the
        // device tree through its proxy (orchard_device::m1n1_board).
        orchard_usb::Mode::M1n1 => UsbMode::M1n1,
        _ => return None,
    };
    let device = match found {
        Ok(b) => describe(catalog, &b, ecid),
        Err(_) => unknown(ecid, &format!("Unknown device (chip {chip:#x}, board {board:#x})")),
    };
    Some(Seen { device, mode })
}

/// The board a listed device is of, where it tells: what the boot ROM,
/// iBoot, Pongo or MediaTek's boot ROM names ([`identify`]), or the board
/// an Orchard system's serial names (`BOARD:`). None for a device running
/// iOS, which says it only when asked.
pub fn board_of(catalog: &Catalog, usb: &orchard_usb::Device) -> Option<String> {
    if let Some(seen) = identify(catalog, usb).filter(|s| !s.device.board.is_empty()) {
        return Some(seen.device.board);
    }
    let reported = usb.identity.board.as_deref()?;
    Some(catalog.board_reported(reported).map(|b| b.name).unwrap_or_else(|_| reported.to_owned()))
}

/// The boards USB shows only in their boot ROM's download mode (a chip
/// with a `[brom]`, the mediatek-brom route), as the flow describes them
/// before one is seen: Connect offers their steps into it (1.2's link,
/// 5.23). Supported boards only.
pub fn download_boards(catalog: &Catalog) -> Vec<Device> {
    let names = catalog.boards().unwrap_or_default();
    names
        .into_iter()
        .filter_map(|name| catalog.board(&name).ok())
        .filter(|board| catalog.board_chip(board).is_ok_and(|chip| chip.brom.is_some()))
        .map(|board| describe(catalog, &board, ""))
        .filter(|device| device.support == Support::Supported && device.model.download_mode())
        .collect()
}

/// The boards whose ramdisk starts through Pongo, which takes the first
/// device it finds (`ramdisk_access::through_pongo`, by the chip): the flow
/// asks for the other devices to be unplugged only there.
pub fn ramdisk_through_pongo(catalog: &Catalog) -> Vec<String> {
    let names = catalog.boards().unwrap_or_default();
    names.into_iter().filter(|name| catalog.board(name).and_then(|board| catalog.board_chip(&board)).is_ok_and(|chip| ramdisk_access::through_pongo(&chip.soc))).collect()
}

/// Whether Touch ID's own calibration goes with a device's own system
/// (orchard docs/remove-ios.md): the A8 to A10 chips, on a model with a
/// home button. Erased with that system, only restoring it brings it back.
pub fn has_calibration(chip: &str, model: Model) -> bool {
    let chip = chip.trim_end_matches(|c: char| c.is_ascii_uppercase());
    matches!(chip, "A8" | "A9" | "A10") && matches!(model, Model::IpadHome | Model::IphoneHome)
}

/// The boards whose Touch ID calibration goes with their own system
/// ([`has_calibration`]), for the flow (`Flow::touch_id_boards`).
pub fn touch_id_boards(catalog: &Catalog) -> Vec<String> {
    let names = catalog.boards().unwrap_or_default();
    names
        .into_iter()
        .filter(|name| {
            let Ok(board) = catalog.board(name) else { return false };
            let model = describe(catalog, &board, "").model;
            catalog.board_chip(&board).is_ok_and(|chip| has_calibration(&chip.name, model))
        })
        .collect()
}

/// A device no board of the data is known for: shown, never installed on.
fn unknown(id: &str, name: &str) -> Device {
    Device {
        id: DeviceId(id.to_owned()),
        board: String::new(),
        name: name.to_owned(),
        model: Model::IpadHome,
        sequence: Sequence::HomePower,
        support: Support::Unsupported,
        os: OsVersion::Unknown,
        routes: Routes::default(),
        arm: false,
        a11: false,
        passcode: None,
        whole_device: false,
    }
}

/// The ECID as the device's id: lower-case hex without leading zeros, so the
/// boot ROM's padded form and the install system's plain one are the same.
pub fn ecid_key(ecid: &str) -> String {
    orchard_usb::ecid_key(ecid)
}

/// The mode of one of Orchard's own systems, for a device already known by
/// its ECID from an earlier DFU sighting.
fn orchard_mode(usb: &orchard_usb::Device) -> Option<UsbMode> {
    match (usb.mode, usb.system) {
        (orchard_usb::Mode::Linux, Some(orchard_usb::System::Install)) => Some(UsbMode::Install),
        // Any other Linux of ours: "Linux is running".
        (orchard_usb::Mode::Linux, _) => Some(UsbMode::Installed),
        (orchard_usb::Mode::Pongo, _) => Some(UsbMode::Pongo),
        (orchard_usb::Mode::M1n1, _) => Some(UsbMode::M1n1),
        _ => None,
    }
}

/// Turns successive USB listings into attach and detach events.
#[derive(Debug, Default)]
pub struct Watcher {
    present: BTreeMap<DeviceId, Seen>,
    /// Devices seen in DFU or recovery, to recognise them by ECID once they
    /// run the install system or the installed one, which report no chip.
    known: BTreeMap<DeviceId, Device>,
    /// The raw USB device of each install system present, to open its receiver.
    install: BTreeMap<DeviceId, orchard_usb::Device>,
    /// The raw USB device of each device running iPadOS, for its UDID.
    normal: BTreeMap<DeviceId, orchard_usb::Device>,
    /// What devices running iPadOS said about themselves (lockdown), by UDID.
    told: BTreeMap<String, lockdown::Answers>,
    /// Where each device was last seen: its USB port, which stays while it
    /// changes modes on the same cable.
    locations: BTreeMap<DeviceId, String>,
}

impl Watcher {
    /// The install system's USB device for `id`, while it is present.
    pub fn install_system(&self, id: &DeviceId) -> Option<&orchard_usb::Device> {
        self.install.get(id)
    }

    /// The USB device of `id` while it runs iPadOS: its UDID is what usbmux
    /// addresses it by.
    pub fn normal_device(&self, id: &DeviceId) -> Option<&orchard_usb::Device> {
        self.normal.get(id)
    }

    /// The UDID of `id` while it runs iPadOS: what usbmuxd and lockdown
    /// know it by.
    pub fn udid(&self, id: &DeviceId) -> Option<String> {
        self.normal.get(id).and_then(|usb| usb.identity.udid.clone())
    }

    /// Notes what a device running iPadOS said about itself (its model and,
    /// when it tells, its ECID), so it is recognised without a DFU sighting.
    pub fn learn(&mut self, udid: &str, answers: lockdown::Answers) {
        self.told.insert(udid.to_ascii_lowercase(), answers);
    }

    /// The model a device running iOS told (lockdown), if it did.
    pub fn told_product(&self, usb: &orchard_usb::Device) -> Option<String> {
        self.told.get(usb.identity.udid.as_deref()?)?.product.clone()
    }

    /// A listed device's board, as far as it tells: what USB shows, else the
    /// board of the model it told while running iOS.
    pub fn board_of(&self, catalog: &Catalog, usb: &orchard_usb::Device) -> Option<String> {
        board_of(catalog, usb).or_else(|| catalog.board_for_product(&self.told_product(usb)?).ok().map(|b| b.name))
    }

    /// Whether this UDID has been asked about.
    pub fn knows(&self, udid: &str) -> bool {
        self.told.contains_key(&udid.to_ascii_lowercase())
    }

    /// Which known device a device running iPadOS is. Its ECID, when the
    /// UDID carries one (A12 and later); otherwise, on older chips whose UDID
    /// is a hash, the one known device that isn't present in another mode,
    /// and only while it is the only device running iPadOS. The companion
    /// confirms the ECID once it answers.
    fn normal_owner(&mut self, catalog: &Catalog, usb: &orchard_usb::Device, listing: &[orchard_usb::Device], others: &[Seen]) -> Option<Device> {
        let told = usb.identity.udid.as_deref().and_then(|u| self.told.get(u)).cloned().unwrap_or_default();
        if let Some(ecid) = usb.identity.ecid.as_deref().or(told.ecid.as_deref()) {
            let id = DeviceId(ecid_key(ecid));
            if let Some(device) = self.known.get(&id) {
                return Some(device.clone());
            }
            // Plugged in running iPadOS: its model names the board.
            let board = told.product.as_deref().and_then(|p| catalog.board_for_product(p).ok())?;
            let device = describe(catalog, &board, &id.0);
            self.known.insert(id, device.clone());
            return Some(device);
        }
        let running = listing.iter().filter(|d| d.mode == orchard_usb::Mode::Normal).count();
        let absent: Vec<&Device> =
            self.known.values().filter(|d| !others.iter().any(|s| s.device.id == d.id)).collect();
        // ... and only at the port it was seen at: another iPhone plugged in
        // elsewhere isn't it.
        if let (1, [only]) = (running, absent.as_slice()) {
            if self.locations.get(&only.id).is_none_or(|at| *at == usb.location) {
                return Some((*only).clone());
            }
        }
        // No ECID told and no known device it could be: the model alone shows
        // which device to put in DFU (1.2). Its DFU sighting brings the ECID.
        let product = told.product.as_deref()?;
        let udid = usb.identity.udid.as_deref()?;
        catalog.board_for_product(product).ok().map(|board| describe(catalog, &board, &format!("udid-{udid}")))
    }

    /// Where a device was last seen on USB.
    pub fn location(&self, id: &DeviceId) -> Option<&str> {
        self.locations.get(id).map(String::as_str)
    }

    /// Where each device was last seen on USB.
    pub fn locations(&self) -> &BTreeMap<DeviceId, String> {
        &self.locations
    }

    /// A listed device's ECID: from the boot ROM or iBoot, or what it said
    /// while running iOS.
    pub fn ecid(&self, usb: &orchard_usb::Device) -> Option<String> {
        let told = || usb.identity.udid.as_deref().and_then(|u| self.told.get(u)).and_then(|t| t.ecid.clone());
        usb.identity.ecid.clone().or_else(told)
    }

    /// The Apple devices in `listing` other than `target` (any mode), by the
    /// shared rule (orchard_usb::others): its ECID, else the port it was
    /// last seen at. A device running iOS that told its ECID is known by it.
    pub fn others(&self, listing: &[orchard_usb::Device], target: Option<&DeviceId>) -> Vec<orchard_usb::Device> {
        let listing: Vec<orchard_usb::Device> = listing
            .iter()
            .cloned()
            .map(|mut d| {
                if d.identity.ecid.is_none() {
                    let told = d.identity.udid.as_deref().and_then(|u| self.told.get(u)).and_then(|t| t.ecid.clone());
                    d.identity.ecid = told;
                }
                d
            })
            .collect();
        let target = target.map(|id| orchard_usb::Target {
            // Ids that aren't an ECID: a device known only by its UDID or board.
            ecid: (!id.0.contains('-')).then_some(id.0.as_str()),
            location: self.locations.get(id).map(String::as_str),
        });
        orchard_usb::others(&listing, target).into_iter().cloned().collect()
    }

    /// Whether a listed device is `target` itself: by its ECID where both
    /// are known, else by the port the target was last seen at. Unlike an
    /// empty `others`, this is not true of a device the rule merely ignores.
    pub fn is_target(&self, device: &orchard_usb::Device, target: &DeviceId) -> bool {
        let told = device.identity.udid.as_deref().and_then(|u| self.told.get(u)).and_then(|t| t.ecid.clone());
        let ecid = device.identity.ecid.clone().or(told);
        match (ecid.as_deref(), (!target.0.contains('-')).then_some(target.0.as_str())) {
            (Some(a), Some(b)) => orchard_usb::ecid_key(a) == orchard_usb::ecid_key(b),
            _ => self.locations.get(target).is_some_and(|at| *at == device.location),
        }
    }

    /// Identifies a listing and returns the events since the last one.
    pub fn see(&mut self, catalog: &Catalog, listing: &[orchard_usb::Device]) -> Vec<Event> {
        let mut now = Vec::new();
        self.install.clear();
        self.normal.clear();
        let mut normal = Vec::new();
        for usb in listing {
            if usb.mode == orchard_usb::Mode::Normal {
                normal.push(usb);
                continue;
            }
            // A device waiting in m1n1's proxy names no board: unless this
            // run follows it already (its start may hold the proxy), the
            // board is read from its device tree.
            let filled;
            let usb = match usb.mode == orchard_usb::Mode::M1n1 && !self.locations.values().any(|at| *at == usb.location) {
                true => {
                    filled = orchard_device::m1n1_board::with_board(usb);
                    &filled
                }
                false => usb,
            };
            if let Some(seen) = identify(catalog, usb) {
                self.known.insert(seen.device.id.clone(), seen.device.clone());
                self.locations.insert(seen.device.id.clone(), usb.location.clone());
                now.push(seen);
            } else if let (Some(UsbMode::Installed), None, Some(board)) =
                (orchard_mode(usb), usb.identity.ecid.as_deref(), usb.identity.board.as_deref())
            {
                // The installed system names its board, not the device (it
                // shouldn't broadcast a hardware ID): the one known device of
                // that board if there is one (the one that was just installing),
                // else a device of that board, enough to show it and its DFU
                // steps; in DFU the boot ROM names the device.
                let named = catalog.board_reported(board).map(|b| b.name).unwrap_or_else(|_| board.to_owned());
                let mut of_board = self.known.values().filter(|d| d.board.eq_ignore_ascii_case(&named));
                let device = match (of_board.next(), of_board.next()) {
                    (Some(device), None) => Some(device.clone()),
                    _ => catalog.board_reported(board).ok().map(|b| describe(catalog, &b, &format!("board-{}", b.name))),
                };
                if let Some(device) = device {
                    self.locations.insert(device.id.clone(), usb.location.clone());
                    now.push(Seen { device, mode: UsbMode::Installed });
                }
            } else if let (Some(mode), Some(ecid)) = (orchard_mode(usb), usb.identity.ecid.as_deref()) {
                // Not seen in DFU this run (the installer restarted): the
                // system's serial names its board.
                let id = DeviceId(ecid_key(ecid));
                if !self.known.contains_key(&id) {
                    if let Some(board) = usb.identity.board.as_deref().and_then(|b| catalog.board_reported(b).ok()) {
                        self.known.insert(id.clone(), describe(catalog, &board, &id.0));
                    }
                }
                if let Some(device) = self.known.get(&id) {
                    self.locations.insert(device.id.clone(), usb.location.clone());
                    if mode == UsbMode::Install {
                        self.install.insert(device.id.clone(), usb.clone());
                    }
                    now.push(Seen { device: device.clone(), mode });
                }
            } else if let Some(mode @ (UsbMode::Pongo | UsbMode::M1n1)) = orchard_mode(usb) {
                // A loader names no device: it is the one last seen at this
                // port, where the cable still is.
                let at_port = self.locations.iter().find(|(_, at)| **at == usb.location).map(|(id, _)| id.clone());
                if let Some(device) = at_port.and_then(|id| self.known.get(&id)) {
                    now.push(Seen { device: device.clone(), mode });
                }
            }
        }
        for usb in normal {
            if let Some(mut device) = self.normal_owner(catalog, usb, listing, &now) {
                // Only a device running iOS says which version it runs and whether a passcode is set.
                let told = usb.identity.udid.as_deref().and_then(|u| self.told.get(u));
                if let Some(version) = told.and_then(|t| t.version.as_deref()).and_then(Version::parse) {
                    device.os = OsVersion::Exact(version);
                    if let Some(known) = self.known.get_mut(&device.id) {
                        known.os = device.os;
                    }
                }
                if let Some(passcode) = told.and_then(|t| t.password_protected) {
                    device.passcode = Some(passcode);
                    if let Some(known) = self.known.get_mut(&device.id) {
                        known.passcode = device.passcode;
                    }
                }
                self.locations.insert(device.id.clone(), usb.location.clone());
                self.normal.insert(device.id.clone(), usb.clone());
                now.push(Seen { device, mode: UsbMode::Normal });
            }
        }
        self.update(now)
    }

    /// The events between the last listing and this one: detaches first, then
    /// attaches and mode changes (a mode change is an attach in the new mode).
    pub fn update(&mut self, now: Vec<Seen>) -> Vec<Event> {
        let now: BTreeMap<DeviceId, Seen> = now.into_iter().map(|s| (s.device.id.clone(), s)).collect();
        let mut events = Vec::new();
        for id in self.present.keys() {
            if !now.contains_key(id) {
                events.push(Event::Detached { id: id.clone() });
            }
        }
        for (id, seen) in &now {
            let changed = match self.present.get(id) {
                None => true,
                Some(prev) => prev.mode != seen.mode || (seen.mode == UsbMode::Normal && prev.device.passcode != seen.device.passcode),
            };
            if changed {
                events.push(Event::Attached { device: seen.device.clone(), mode: seen.mode });
            }
        }
        self.present = now;
        events
    }
}

#[cfg(test)]
mod tests {
    /// Touch ID keeps its calibration in the own system on the A8 to A10
    /// with a home button; nowhere else.
    #[test]
    fn touch_id_calibration_goes_with_the_own_system_on_a8_to_a10_with_a_home_button() {
        use orchard_flow::Model;
        for chip in ["A8", "A8X", "A9", "A9X", "A10", "A10X"] {
            assert!(super::has_calibration(chip, Model::IpadHome) && super::has_calibration(chip, Model::IphoneHome), "{chip}");
            assert!(!super::has_calibration(chip, Model::IphoneNoHome), "{chip}: no home button");
        }
        for chip in ["A7", "A11", "A12", "A12Z", "A6"] {
            assert!(!super::has_calibration(chip, Model::IpadHome), "{chip}");
        }
    }

    use super::*;

    #[test]
    fn a_named_device_is_told_by_its_ecid_or_its_port() {
        let device = usb_at(orchard_usb::Mode::Dfu, "CPID:8010 BDID:0C ECID:00000000000000AB", "0x1100000");
        let ecid = device.identity.ecid.clone();
        let only = |ecid: Option<&str>, location: Option<&str>| Only { ecid: ecid.map(str::to_owned), location: location.map(str::to_owned), board: None };
        assert!(only(Some("0xab"), None).is(&device, ecid.as_deref()));
        assert!(!only(Some("ac"), None).is(&device, ecid.as_deref()));
        // Running iOS before it said who it is: not it yet.
        assert!(!only(Some("ab"), None).is(&device, None));
        assert!(only(None, Some("0x1100000")).is(&device, None));
        assert!(!only(None, Some("0x1200000")).is(&device, ecid.as_deref()));
        assert!(!only(Some("ab"), Some("0x1200000")).is(&device, ecid.as_deref()));
        let other_port = usb_at(orchard_usb::Mode::Normal, "", "0x2100000");
        assert!(!only(None, Some("0x100000")).at_requested_port(&other_port));
        assert!(Only::default().is(&device, None));
    }

    #[test]
    fn a_32_bit_board_has_its_status_like_any_other() {
        let root = std::env::temp_dir().join(format!("orchard-runtime-arch-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        };
        for (board, chip, architecture) in [("wide", 0x8010, "arm64"), ("narrow", 0x8950, "arm"), ("plain", 0x8011, "")] {
            write(
                &format!("devices/{board}/device.toml"),
                &format!(
                    "[device]\nname = \"{board}\"\napple_products = [\"iPad{chip},1\"]\ndt_compatible = [\"apple,{board}\"]\n\
                     [match.dfu]\nchip = {chip}\nboard = 1\n[support]\nstatus = \"supported\"\n"
                ),
            );
            write(
                &format!("chips/{board}.toml"),
                &format!("cpid = {chip}\nname = \"A\"\nsoc = \"s{chip}\"\narchitecture = \"{architecture}\"\n"),
            );
        }
        let catalog = Catalog::open(&root).unwrap();
        let support = |name: &str| describe(&catalog, &catalog.board(name).unwrap(), "1").support;
        assert_eq!(support("wide"), Support::Supported);
        assert_eq!(support("plain"), Support::Supported);
        // A 32-bit board has its status too: whether a start reaches it is
        // the boot routes' matter.
        assert_eq!(support("narrow"), Support::Supported);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// DFU mode without a boot ROM mark is kDFU on a board that is entered
    /// that way (`[boot] entries`), where the route starts as from pwned DFU;
    /// on any other board it is the untouched boot ROM.
    #[test]
    fn unmarked_dfu_is_kdfu_on_a_board_entered_through_kdfu() {
        let root = std::env::temp_dir().join(format!("orchard-kdfu-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        };
        for (board, number, entries) in [("phone", 2, "[boot]\nentries = [\"kdfu\"]\n"), ("pad", 4, "")] {
            write(
                &format!("devices/{board}/device.toml"),
                &format!("[device]\nname = \"{board}\"\n[match.dfu]\nchip = 0x8950\nboard = {number}\n{entries}[support]\nstatus = \"supported\"\n"),
            );
        }
        write("chips/s5l8950x.toml", "cpid = 0x8950\nname = \"A6\"\nsoc = \"s5l8950x\"\narchitecture = \"arm\"\n");
        let catalog = Catalog::open(&root).unwrap();
        let mode = |serial: &str| identify(&catalog, &usb(orchard_usb::Mode::Dfu, serial)).unwrap().mode;
        assert_eq!(mode("CPID:8950 BDID:02 ECID:0011223344556677"), UsbMode::PwnedDfu);
        assert_eq!(mode("CPID:8950 BDID:04 ECID:0011223344556677"), UsbMode::Dfu);
        assert_eq!(mode("CPID:8950 BDID:04 ECID:0011223344556677 PWND:[checkm8]"), UsbMode::PwnedDfu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A device left in Pongo by an earlier start is found as it is, with
    /// no DFU sighting in this run: Pongo's serial names its chip, board and
    /// ECID as the boot ROM's does (tools#164). Its ECID tells it from
    /// another device in Pongo.
    #[test]
    fn a_device_in_pongo_is_known_by_its_own_ecid() {
        let root = std::env::temp_dir().join(format!("orchard-pongo-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        };
        write("devices/j85/device.toml", "[device]\nname = \"iPad mini 2\"\n[match.dfu]\nchip = 0x8960\nboard = 10\n[support]\nstatus = \"supported\"\n");
        write("chips/s5l8960x.toml", "cpid = 0x8960\nname = \"A7\"\nsoc = \"s5l8960x\"\narchitecture = \"arm64\"\n");
        let catalog = Catalog::open(&root).unwrap();
        let pongo = |ecid: &str, at: &str| usb_at(orchard_usb::Mode::Pongo, &format!("CPID:8960 BDID:0A ECID:{ecid} SRTG:[PongoOS-2.6.3-e98323f8]"), at);
        let mut w = Watcher::default();
        let events = w.see(&catalog, &[pongo("000012345678ABCD", "port-1")]);
        match &events[..] {
            [Event::Attached { device, mode: UsbMode::Pongo }] => {
                assert_eq!((device.id.0.as_str(), device.board.as_str()), ("12345678abcd", "j85"));
            }
            other => panic!("{other:?}"),
        }
        // Another iPad in Pongo is another device, whatever port it is at.
        let events = w.see(&catalog, &[pongo("000012345678ABCD", "port-1"), pongo("00000000000000B2", "port-2")]);
        assert!(matches!(&events[..], [Event::Attached { device, mode: UsbMode::Pongo }] if device.id.0 == "b2"), "{events:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn seen(ecid: &str, mode: UsbMode) -> Seen {
        Seen {
            device: Device {
                id: DeviceId(ecid.into()),
                board: "j71b".into(),
                name: "iPad (6th generation)".into(),
                model: Model::IpadHome,
                sequence: Sequence::HomePower,
                support: Support::Supported,
                os: OsVersion::Unknown,
                routes: Routes::default(),
                arm: false,
                a11: false,
                passcode: None,
                whole_device: false,
            },
            mode,
        }
    }

    fn usb(mode: orchard_usb::Mode, serial: &str) -> orchard_usb::Device {
        usb_at(mode, serial, &format!("loc-{serial}"))
    }

    fn usb_at(mode: orchard_usb::Mode, serial: &str, location: &str) -> orchard_usb::Device {
        orchard_usb::Device {
            approval_pending: false,
            mode,
            system: None,
            location: location.into(),
            address: 1,
            product: None,
            identity: match mode {
                orchard_usb::Mode::Normal => orchard_usb::Identity::from_udid(serial),
                _ => orchard_usb::Identity::parse(serial),
            },
        }
    }

    #[test]
    fn a_device_running_ipados_is_the_known_one_only_when_nothing_else_could_be() {
        let catalog = Catalog::open(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join("orchard").as_path());
        let Ok(catalog) = catalog else { return };
        let dfu = usb_at(orchard_usb::Mode::Dfu, "CPID:8010 BDID:0C ECID:0011223344556677", "port-1");
        let ipados = usb_at(orchard_usb::Mode::Normal, "0123456789abcdef0123456789abcdef01234567", "port-1");
        let other = usb(orchard_usb::Mode::Normal, "1111111111111111111111111111111111111111");
        let mut w = Watcher::default();
        w.see(&catalog, std::slice::from_ref(&dfu));
        let events = w.see(&catalog, std::slice::from_ref(&ipados));
        // A mode change is an attach in the new mode.
        assert!(matches!(&events[..], [Event::Attached { mode: UsbMode::Normal, .. }]), "{events:?}");
        assert!(w.normal_device(&DeviceId("11223344556677".into())).is_some());
        // Two devices running iPadOS: neither is attributed.
        let events = w.see(&catalog, &[ipados.clone(), other]);
        assert!(matches!(&events[..], [Event::Detached { .. }]), "{events:?}");
        // A UDID with an ECID names its device.
        let mut w = Watcher::default();
        w.see(&catalog, std::slice::from_ref(&dfu));
        let modern = usb(orchard_usb::Mode::Normal, "00008010-0011223344556677");
        let events = w.see(&catalog, &[modern, usb(orchard_usb::Mode::Normal, "2222222222222222222222222222222222222222")]);
        assert!(events.iter().any(|e| matches!(e, Event::Attached { mode: UsbMode::Normal, .. })), "{events:?}");
    }

    #[test]
    fn ecids_compare_without_padding() {
        assert_eq!(ecid_key("0011223344556677"), ecid_key("11223344556677"));
        assert_eq!(ecid_key("0x1A2B"), "1a2b");
    }

    #[test]
    fn a_named_board_takes_only_devices_of_it() {
        let only = Only { board: Some("tank".into()), ..Only::default() };
        assert!(only.board_is(Some("tank")) && only.board_is(Some("TANK")));
        assert!(!only.board_is(Some("j71b")));
        assert!(!only.board_is(None), "a device that has not told its board is not it yet");
        assert!(Only::default().board_is(None), "no board named: any");
    }

    #[test]
    fn a_device_running_ios_has_the_board_of_the_model_it_told() {
        let Ok(catalog) = Catalog::open(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join("orchard").as_path()) else { return };
        let mut watcher = Watcher::default();
        let udid = "0123456789abcdef0123456789abcdef01234567";
        let ios = usb_at(orchard_usb::Mode::Normal, udid, "2-1");
        assert_eq!(watcher.board_of(&catalog, &ios), None);
        watcher.learn(udid, lockdown::Answers { product: Some("iPhone5,1".into()), ..Default::default() });
        assert_eq!(watcher.board_of(&catalog, &ios).as_deref(), Some("n41"));
    }

    #[test]
    fn a_named_ecid_may_be_typed_in_decimal() {
        // Made up: 0x5f6e7d8c9b, as ideviceinfo prints it.
        let only = Only { ecid: Some("409875614875".into()), location: None, board: None };
        let phone = usb(orchard_usb::Mode::Normal, "2222222222222222222222222222222222222222");
        assert!(only.is(&phone, Some("0000005f6e7d8c9b")));
        assert!(!only.is(&phone, Some("0000005f6e7d8c9c")));
        assert!(!only.is(&phone, None), "a device that has not told its ECID is not it yet");
    }

    #[test]
    fn layouts_by_product() {
        assert_eq!(layout("iPad7,5"), (Model::IpadHome, Sequence::HomePower));
        assert_eq!(layout("iPad11,6"), (Model::IpadHome, Sequence::HomePower)); // iPad 8
        assert_eq!(layout("iPad12,1"), (Model::IpadHome, Sequence::HomePower)); // iPad 9
        assert_eq!(layout("iPad8,1"), (Model::IpadNoHome, Sequence::VolumeSequence)); // iPad Pro 11-inch (2018)
        assert_eq!(layout("iPad8,12"), (Model::IpadNoHome, Sequence::VolumeSequence)); // iPad Pro 12.9-inch (2020)
        assert_eq!(layout("iPad13,1"), (Model::IpadNoHome, Sequence::VolumeSequence)); // iPad Air 4
        assert_eq!(layout("iPhone8,1"), (Model::IphoneHome, Sequence::HomePower));
        assert_eq!(layout("iPhone9,3"), (Model::IphoneHome, Sequence::VolumeDownSide));
        assert_eq!(layout("iPhone10,4"), (Model::IphoneHome, Sequence::VolumeSequence));
        assert_eq!(layout("iPhone10,6"), (Model::IphoneNoHome, Sequence::VolumeSequence));
        assert_eq!(layout("iPhone11,8"), (Model::IphoneNoHome, Sequence::VolumeSequence));
        assert_eq!(layout("iPhone12,8"), (Model::IphoneHome, Sequence::VolumeSequence));
        assert_eq!(layout("iPod9,1"), (Model::Ipod, Sequence::HomePower));
        assert_eq!(layout("iPod5,1"), (Model::Ipod, Sequence::HomePower));
        assert_eq!(layout("AppleTV6,2"), (Model::AppleTvCable, Sequence::Cable));
        assert_eq!(layout("AppleTV5,3"), (Model::AppleTvRemote, Sequence::MenuPlayPause));
    }

    #[test]
    fn watcher_reports_attach_mode_change_and_detach_once() {
        let mut w = Watcher::default();
        assert!(matches!(w.update(vec![seen("a", UsbMode::Recovery)])[..], [Event::Attached { mode: UsbMode::Recovery, .. }]));
        assert!(w.update(vec![seen("a", UsbMode::Recovery)]).is_empty(), "unchanged: nothing");
        assert!(matches!(w.update(vec![seen("a", UsbMode::Dfu)])[..], [Event::Attached { mode: UsbMode::Dfu, .. }]));
        assert!(matches!(w.update(vec![])[..], [Event::Detached { .. }]));
    }

    /// In an orchard checkout (`ORCHARD_TEST_DATA`): a 32-bit board has the
    /// ramdisk route exactly where its boot data names Apple's restore
    /// system, and every board still has its ways to start.
    #[test]
    fn a_32_bit_board_has_the_ramdisk_route_with_its_restore_system() {
        let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let catalog = Catalog::open(std::path::Path::new(&dir)).unwrap();
        let mut with = Vec::new();
        for name in catalog.boards().unwrap() {
            let Ok(board) = catalog.board(&name) else { continue };
            let Ok(chip) = catalog.board_chip(&board) else { continue };
            if chip.image_format != "img3" {
                continue;
            }
            let routes = routes_of(&catalog, &board);
            let offered = routes.access.iter().any(|a| a.helper == Helper::Ramdisk);
            assert_eq!(offered, board.names_inputs(&["RestoreRamDisk", "RestoreKernelCache"]), "{}", board.name);
            assert!(!routes.boot.is_empty() || !board.has_boot_data(), "{}: the routes file reads", board.name);
            if offered {
                with.push(board.name.clone());
            }
        }
        eprintln!("the ramdisk route on: {with:?}");
        assert!(with.iter().any(|name| name == "n94"), "{with:?}");
    }

    /// The installer's device (j71b's chip and board, ECID 11223344556677)
    /// on port-1 in DFU, then its other modes on the same cable.
    fn the_ipad_and_another_device(catalog: &Catalog) {
        let dfu = usb_at(orchard_usb::Mode::Dfu, "CPID:8010 BDID:0C ECID:0011223344556677", "port-1");
        let id = DeviceId("11223344556677".into());
        let mut w = Watcher::default();
        w.see(catalog, std::slice::from_ref(&dfu));
        let others = |w: &Watcher, listing: &[orchard_usb::Device]| w.others(listing, Some(&id)).len();
        // Its own modes, and the moments between them, are never another device.
        let pongo = usb_at(orchard_usb::Mode::Pongo, "CPID:8010 ECID:0011223344556677", "port-1");
        let ios = usb_at(orchard_usb::Mode::Normal, "0123456789abcdef0123456789abcdef01234567", "port-1");
        let m1n1 = usb_at(orchard_usb::Mode::M1n1, "", "port-1");
        for listing in [vec![dfu.clone()], vec![], vec![pongo.clone()], vec![ios.clone()], vec![m1n1]] {
            assert_eq!(others(&w, &listing), 0, "{listing:?}");
        }
        // An iPhone running iOS (a UDID that is a hash) on another port, beside
        // the iPad in DFU, and alone while the iPad is off USB after checkm8.
        let phone = usb_at(orchard_usb::Mode::Normal, "1111111111111111111111111111111111111111", "port-2");
        assert_eq!(others(&w, &[dfu.clone(), phone.clone()]), 1);
        assert_eq!(others(&w, std::slice::from_ref(&phone)), 1);
        // ... and the watcher doesn't take it for the iPad having restarted.
        let events = w.see(catalog, std::slice::from_ref(&phone));
        assert!(!events.iter().any(|e| matches!(e, Event::Attached { device, .. } if device.id == id)), "{events:?}");
        // A device whose UDID carries its ECID, even on the iPad's port.
        let modern = usb_at(orchard_usb::Mode::Normal, "00008020-0099887766554433", "port-1");
        assert_eq!(others(&w, std::slice::from_ref(&modern)), 1);
        // Plugged in mid-run, while the iPad runs Pongo.
        assert_eq!(others(&w, &[pongo, phone]), 1);
    }

    /// A launch that names no device runs its flow as an install does: the
    /// device is its target by its ECID, so it is still the one when it comes
    /// back at another USB port (kDFU from iOS, a restart), and another device
    /// at its first port is not.
    #[test]
    fn a_launch_follows_its_device_to_another_port() {
        let id = DeviceId(ecid_key("1234"));
        let mut w = Watcher::default();
        let udid = "0123456789abcdef0123456789abcdef01234567";
        w.learn(udid, lockdown::Answers { ecid: Some("1234".into()), ..Default::default() });
        let ios = usb_at(orchard_usb::Mode::Normal, udid, "2-1");
        let kdfu = usb_at(orchard_usb::Mode::Dfu, "CPID:8942 ECID:0000000000001234", "2-2");
        let stranger = usb_at(orchard_usb::Mode::Dfu, "CPID:8942 ECID:00000000000004D2", "2-1");
        assert!(w.is_target(&ios, &id));
        assert!(w.is_target(&kdfu, &id));
        assert!(w.others(std::slice::from_ref(&kdfu), Some(&id)).is_empty());
        assert!(!w.is_target(&stranger, &id));
        assert_eq!(w.others(&[kdfu, stranger], Some(&id)).len(), 1);
    }

    #[test]
    fn another_device_is_never_the_ipad() {
        let catalog = Catalog::open(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join("orchard").as_path());
        let Ok(catalog) = catalog else { return };
        the_ipad_and_another_device(&catalog);
    }

}
