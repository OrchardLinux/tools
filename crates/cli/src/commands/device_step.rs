//! Which device a command is about, as its first step: the one that is
//! connected, or the person's choice.
use super::prompts::{Key, Ui, LEFT};
use crate::args::Global;
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_usb::Mode;
use std::time::{Duration, Instant};

/// What the running system calls itself on USB ("Debian").
pub fn system_on(usb: &orchard_usb::Device) -> &str {
    usb.product.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or("Linux")
}

/// A device a command can work on.
pub struct Found {
    pub usb: orchard_usb::Device,
    /// None where nothing says which device it is: an iPhone that runs iOS
    /// but doesn't answer this computer tells it in DFU mode.
    pub device: Option<orchard_flow::Device>,
    /// What iOS said, where it runs.
    pub ios: Option<orchard_runtime::lockdown::Answers>,
    /// Our ramdisk runs on it, from an earlier run.
    pub ramdisk: Option<orchard_runtime::ramdisk_access::Status>,
}

impl Found {
    pub fn name(&self) -> String {
        self.device.as_ref().map(|d| d.name.clone()).or_else(|| self.usb.product.clone()).unwrap_or_else(|| "Device".into())
    }

    /// What it runs, as the list shows it.
    pub fn runs(&self) -> String {
        if self.ramdisk.is_some() {
            return "Ramdisk".into();
        }
        match (self.usb.mode, &self.ios) {
            (Mode::Normal, Some(a)) => {
                let product = a.product.as_deref().unwrap_or_default();
                let version = a.version.as_deref().unwrap_or_default();
                let major = version.split('.').next().and_then(|m| m.parse::<u32>().ok()).unwrap_or(0);
                let os = match product {
                    p if p.starts_with("AppleTV") => "tvOS",
                    p if p.starts_with("iPad") && major >= 13 => "iPadOS",
                    _ => "iOS",
                };
                format!("{os} {version}").trim_end().to_owned()
            }
            (Mode::Normal, None) => "iOS".into(),
            (Mode::Linux, _) => system_on(&self.usb).to_owned(),
            (Mode::Dfu, _) => "DFU".into(),
            (Mode::Recovery, _) => "Recovery".into(),
            (mode, _) => mode.as_str().to_owned(),
        }
    }
}

/// The connected devices a command can work on, of those the flags leave.
fn devices(global: &Global, catalog: &Catalog) -> Vec<Found> {
    let selector = global.selector(None);
    let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
    let listed: Vec<orchard_usb::Device> = orchard_usb::list()
        .unwrap_or_default()
        .into_iter()
        .filter(|d| matches!(d.mode, Mode::Normal | Mode::Recovery | Mode::Dfu | Mode::Pongo) || (d.mode == Mode::Linux && d.system.is_some()))
        .filter(|d| selector.matches(d))
        .collect();
    let told = super::devices::ask(&listed);
    listed
        .into_iter()
        .filter_map(|usb| {
            let ios = match usb.identity.udid.as_ref().and_then(|udid| told.get(udid)) {
                Some(super::devices::Told::Ios(answers)) => Some(answers.clone()),
                _ => None,
            };
            let ramdisk = match usb.identity.udid.as_ref().and_then(|udid| told.get(udid)) {
                Some(super::devices::Told::Ramdisk) => usb.identity.udid.as_deref().and_then(|udid| orchard_runtime::ramdisk_access::status(socket, udid).ok()),
                _ => None,
            };
            let product = ramdisk.as_ref().map(|s| s.machine.clone()).or_else(|| ios.as_ref().and_then(|a| a.product.clone()));
            let board = orchard_device::select::board_of(catalog, &usb, product.as_deref());
            // Only Apple's devices have an iOS and its DFU mode.
            if board.as_ref().is_some_and(|b| matches!(b.maker.as_str(), "amazon" | "samsung")) {
                return None;
            }
            let device = board.map(|board| {
                let ecid = ramdisk.as_ref().map(|s| s.ecid.clone()).or_else(|| ios.as_ref().and_then(|a| a.ecid.clone())).or_else(|| usb.identity.ecid.clone()).unwrap_or_default();
                let mut device = orchard_runtime::describe(catalog, &board, &ecid);
                if let Some(version) = ios.as_ref().and_then(|a| a.version.as_deref()).and_then(orchard_flow::Version::parse) {
                    device.os = orchard_flow::OsVersion::Exact(version);
                }
                device.passcode = ios.as_ref().and_then(|a| a.password_protected);
                device
            });
            Some(Found { usb, device, ios, ramdisk })
        })
        .collect()
}

/// Some ways into a device take the first one they find: every other iPhone or
/// iPad has to go first. Asked before the DFU steps, not after them, and it
/// goes on by itself once they are unplugged. A script is refused by the
/// start itself.
pub fn only_one(ui: &Ui, global: &Global, catalog: &Catalog, usb: &orchard_usb::Device, name: &str) -> Result<()> {
    if !ui.asks() {
        return Ok(());
    }
    let target = orchard_usb::Target { ecid: usb.identity.ecid.as_deref(), location: Some(&usb.location) };
    let others = || -> Vec<String> { orchard_usb::others(&orchard_usb::list().unwrap_or_default(), Some(target)).into_iter().map(|d| d.location.clone()).collect() };
    let mut there = others();
    if there.is_empty() {
        return Ok(());
    }
    let title = |there: &[String]| {
        let mut every = global.clone();
        every.device = crate::args::DeviceArgs { location: there.first().cloned(), ..Default::default() };
        match (there.len(), devices(&every, catalog).first()) {
            (1, Some(other)) => format!("Unplug your {}", brief(&other.name())),
            (1, None) => "Unplug the other device".to_owned(),
            _ => "Unplug the other devices".to_owned(),
        }
    };
    let mut said = title(&there);
    let why = format!("Only the {} can be connected for this.", brief(name));
    super::term::forget_typed();
    loop {
        ui.step(&said, |room| vec![super::prompts::ink(super::term::FG, &super::term::cut_end(&why, room))]);
        if ui.key(Duration::from_millis(300)) == Key::Leave {
            ui.step_over(&said, None);
            return Err(Error::new(Code::Refused, LEFT));
        }
        let now = others();
        if now.is_empty() {
            ui.step_over(&said, Some("Unplugged"));
            return Ok(());
        }
        if now != there {
            said = title(&now);
            there = now;
        }
    }
}

/// The one device `global` names, where it says which it is and Linux
/// supports it.
pub fn known(global: &Global, catalog: &Catalog) -> Option<orchard_flow::Device> {
    let mut found = devices(global, catalog);
    let only = if found.len() == 1 { found.remove(0) } else { return None };
    only.device.filter(|device| device.support != orchard_flow::Support::Unsupported)
}

/// The device to work on: the only one there, or the person's choice. With
/// none connected a person is asked for one, and a script waits `wait` seconds.
pub fn choose_device(global: &Global, catalog: &Catalog, wait: u64, ui: &Ui) -> Result<Found> {
    choose_or(global, catalog, wait, ui, None).map(|found| found.expect("nothing else was offered"))
}

/// As [`choose_device`], where one of the devices that are no iPhone or iPad
/// will do too (`other`: its name, offered with a key while none is there).
/// None: such a one is connected, or was asked for.
pub fn choose_or(global: &Global, catalog: &Catalog, wait: u64, ui: &Ui, other: Option<&str>) -> Result<Option<Found>> {
    loop {
        match choose_once(global, catalog, wait, ui, other)? {
            Choice::Device(found) => return Ok(Some(*found)),
            Choice::Other => return Ok(None),
            Choice::Again => {}
        }
    }
}

enum Choice {
    Device(Box<Found>),
    /// One that is no iPhone or iPad.
    Other,
    /// Another device was connected meanwhile: the choice is a new one.
    Again,
}

fn choose_once(global: &Global, catalog: &Catalog, wait: u64, ui: &Ui, other: Option<&str>) -> Result<Choice> {
    // A person at the terminal is waited for without a limit.
    let patient = ui.asks() && wait == 0;
    let mut until = Instant::now() + Duration::from_secs(wait);
    let mut asked = false;
    // One that was just connected takes a moment to say who it is.
    let mut settle = None;
    let mut found = loop {
        if other.is_some() {
            let not_apple = |d: &orchard_usb::Device| matches!(d.mode, Mode::Brom | Mode::Preloader | Mode::Fastboot | Mode::SamsungDownload);
            if orchard_usb::list().unwrap_or_default().iter().any(not_apple) {
                return Ok(Choice::Other);
            }
            match ui.key(Duration::ZERO) {
                Key::Char('f' | 'F') if asked => return Ok(Choice::Other),
                Key::Leave => return Err(Error::new(Code::Refused, LEFT)),
                _ => {}
            }
        }
        let found = devices(global, catalog);
        let silent = found.iter().any(|f| f.usb.mode == Mode::Normal && f.device.is_none());
        if !found.is_empty() {
            let since = *settle.get_or_insert_with(Instant::now);
            if !silent || since.elapsed() >= Duration::from_secs(3) {
                break found;
            }
            until = until.max(Instant::now() + Duration::from_secs(4));
        }
        if !patient && Instant::now() >= until {
            return Err(Error::new(Code::NoDevice, "no iPhone or iPad is connected").hint("connect it by USB and run this again"));
        }
        if found.is_empty() && !asked {
            asked = true;
            match other {
                Some(other) => ui.now(&format!("Connect your iPhone or iPad by USB (f: {other})")),
                None => ui.now("Connect your iPhone or iPad by USB"),
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    let there: Vec<String> = found.iter().map(|f| f.usb.location.clone()).collect();
    if found.len() > 1 {
        if !ui.asks() {
            return Err(Error::new(Code::Ambiguous, format!("{} iPhones or iPads are connected", found.len())).hint(orchard_device::select::NAME_ONE));
        }
        // "(Wi-Fi)" and the like only where it tells two of them apart.
        let names: Vec<String> = found.iter().map(Found::name).collect();
        let shown = |i: usize| {
            let short = brief(&names[i]);
            let alone = names.iter().filter(|name| brief(name) == short).count() == 1;
            if alone { short } else { &names[i] }.to_owned()
        };
        let rows: Vec<(String, String)> = found.iter().enumerate().map(|(i, f)| (shown(i), f.runs())).collect();
        let index = ui.choose("Device", &rows).ok_or_else(|| Error::new(Code::Refused, LEFT))?;
        return Ok(unlocked(found.swap_remove(index), &there, global, catalog, ui)?.map_or(Choice::Again, |found| Choice::Device(Box::new(found))));
    }
    let Some(only) = unlocked(found.remove(0), &there, global, catalog, ui)? else { return Ok(Choice::Again) };
    ui.answered("Device", &format!("{} · {}", brief(&only.name()), only.runs()));
    Ok(Choice::Device(Box::new(only)))
}

/// Whether it runs iOS and doesn't say which device it is, as a locked one.
fn silent(found: &Found) -> bool {
    found.usb.mode == Mode::Normal && found.device.is_none() && found.ios.is_none() && found.ramdisk.is_none()
}

/// `found` once it says which device it is: a locked one doesn't, and what
/// comes next depends on it. A person is asked to unlock it; taken into DFU
/// mode by hand it goes on too. None: a device came that wasn't `there`.
fn unlocked(found: Found, there: &[String], global: &Global, catalog: &Catalog, ui: &Ui) -> Result<Option<Found>> {
    if !ui.asks() || !silent(&found) {
        return Ok(Some(found));
    }
    let at = found.usb.location.clone();
    // The Mac's usbmuxd gives up on a device that stays locked for some
    // minutes: it is on USB, and no unlocking is heard before a replug, which
    // orchard does itself where it can.
    let mut dropped = dropped(&found.usb) && !reconnected(ui, &found.usb);
    match dropped {
        true => ask_to_replug(ui, found.usb.product.as_deref()),
        false => ask_to_unlock(ui, found.usb.product.as_deref()),
    }
    let began = Instant::now();
    loop {
        // Not more often: each question it leaves open stays one for a while.
        let next = Instant::now() + Duration::from_secs(2);
        while Instant::now() < next {
            ui.waited(began)?;
            if ui.key(Duration::from_millis(100)) == Key::Leave {
                return Err(Error::new(Code::Refused, LEFT));
            }
        }
        let now = devices(global, catalog);
        if came(there, &now) {
            return Ok(None);
        }
        match now.into_iter().find(|f| f.usb.location == at) {
            Some(found) if !silent(&found) => return Ok(Some(found)),
            // Tried once each time it is given up on.
            Some(found) if !dropped && self::dropped(&found.usb) => {
                dropped = !reconnected(ui, &found.usb);
                match dropped {
                    true => ask_to_replug(ui, found.usb.product.as_deref()),
                    false => ui.now(&waiting(found.usb.product.as_deref())),
                }
            }
            Some(found) => dropped = dropped && self::dropped(&found.usb),
            None => {}
        }
    }
}

/// Whether a device is connected that wasn't `there`. One that left changes
/// nothing: the person chose the locked one, and it may only be replugged.
fn came(there: &[String], now: &[Found]) -> bool {
    now.iter().any(|f| !there.contains(&f.usb.location))
}

/// Whether usbmuxd answers and doesn't have `usb`, a device in iOS that is
/// on USB.
fn unlisted(usb: &orchard_usb::Device) -> bool {
    let Some(udid) = usb.identity.udid.as_deref().filter(|_| !usb.approval_pending) else { return false };
    let plain = |udid: &str| udid.replace('-', "").to_ascii_lowercase();
    orchard_runtime::usbmux::devices(std::path::Path::new(orchard_runtime::usbmux::SOCKET)).is_ok_and(|all| !all.iter().any(|d| d.usb && plain(&d.udid) == plain(udid)))
}

/// Whether usbmuxd gave up on it: one that was just plugged in gets the time
/// to be listed.
fn dropped(usb: &orchard_usb::Device) -> bool {
    unlisted(usb) && {
        std::thread::sleep(Duration::from_secs(2));
        unlisted(usb)
    }
}

/// Replugs a device usbmuxd gave up on without a hand on the cable: its hub
/// switches the port off and on, or it is reset where no hub can. Whether
/// usbmuxd has it again.
fn reconnected(ui: &Ui, usb: &orchard_usb::Device) -> bool {
    ui.now(&format!("Reconnecting your {}", word(usb.product.as_deref())));
    let how = match orchard_usb::replug(&usb.location) {
        Ok(true) => "port switched off and on".to_owned(),
        Ok(false) => match orchard_usb::reset_device(usb) {
            Ok(()) => "reset".to_owned(),
            Err(e) => format!("reset: {e}"),
        },
        Err(e) => format!("port: {e}"),
    };
    let since = Instant::now();
    let back = loop {
        // A hub can take ten seconds to have it on USB again.
        std::thread::sleep(Duration::from_millis(500));
        let there = orchard_usb::list().unwrap_or_default().into_iter().find(|d| d.location == usb.location);
        if there.is_some_and(|d| d.mode != Mode::Normal || !unlisted(&d)) {
            break true;
        }
        if since.elapsed() > Duration::from_secs(20) {
            break false;
        }
    };
    orchard_cache::note!("usbmuxd gave up on the device at {}: {how}; {} after {:.1} s", usb.location, if back { "back" } else { "not back" }, since.elapsed().as_secs_f32());
    back
}

fn waiting(product: Option<&str>) -> String {
    format!("Waiting for your {}", word(product))
}

fn word(product: Option<&str>) -> &str {
    product.map(str::trim).filter(|p| matches!(*p, "iPhone" | "iPod")).unwrap_or("iPad")
}

fn ask_to_replug(ui: &Ui, product: Option<&str>) {
    let word = word(product);
    ui.warn(&format!("Unlock your {word}, then unplug the cable at the {word} and plug it back in."));
    ui.now(&waiting(product));
}

/// Asks for the device `product` ("iPhone") to be unlocked.
pub fn ask_to_unlock(ui: &Ui, product: Option<&str>) {
    let word = word(product);
    ui.warn(&format!("Unlock your {word} and tap **Trust**."));
    ui.now(&waiting(product));
}

/// A device's name without its variant in brackets.
pub fn brief(name: &str) -> &str {
    name.split(" (").next().unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The step on the devices connected now, one of them in DFU mode; only
    /// reads: `cargo test -p orchard-cli --lib asks_for_the_others -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs two devices"]
    fn asks_for_the_others_to_be_unplugged() {
        use clap::Parser;
        let global = crate::args::Cli::try_parse_from(["orchard", "resize"]).ok().unwrap().global;
        let catalog = Catalog::open(&global.data_dir().unwrap()).unwrap();
        let usb = orchard_usb::list().unwrap().into_iter().find(|d| d.mode == Mode::Dfu).expect("one in DFU mode");
        let name = orchard_runtime::identify(&catalog, &usb).unwrap().device.name;
        let ended = only_one(&Ui::start("orchard resize", false), &global, &catalog, &usb, &name);
        eprintln!("{:?}", ended.map_err(|e| e.message));
    }

    #[test]
    fn another_device_opens_the_choice_again_and_one_that_left_does_not() {
        let at = |location: &str| {
            let usb = orchard_usb::Device { mode: Mode::Linux, system: None, location: location.into(), address: 1, product: None, identity: Default::default(), approval_pending: false };
            Found { usb, device: None, ios: None, ramdisk: None }
        };
        let locked = ["0x1130000".to_owned()];
        assert!(!came(&locked, &[at("0x1130000")]));
        assert!(came(&locked, &[at("0x1130000"), at("0x100000")]));
        assert!(came(&locked, &[at("0x100000")]));
        // Both were there: the locked one is replugged, the other isn't taken for it.
        let both = ["0x1130000".to_owned(), "0x100000".to_owned()];
        assert!(!came(&both, &[at("0x100000")]) && !came(&both, &[]));
    }

    #[test]
    fn only_a_device_that_says_nothing_in_ios_is_silent() {
        let usb = |mode| orchard_usb::Device { mode, system: None, location: "0x1130000".into(), address: 1, product: Some("iPhone".into()), identity: Default::default(), approval_pending: false };
        let found = |mode, ios| Found { usb: usb(mode), device: None, ios, ramdisk: None };
        assert!(silent(&found(Mode::Normal, None)));
        // In DFU mode by hand it goes on, and so does one that answered.
        assert!(!silent(&found(Mode::Dfu, None)));
        assert!(!silent(&found(Mode::Recovery, None)));
        let answers = orchard_runtime::lockdown::Answers { ecid: None, product: Some("iPhone9,3".into()), version: None, build: None, password_protected: None };
        assert!(!silent(&found(Mode::Normal, Some(answers))));
    }
}
