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
                return Ok(None);
            }
            match ui.key(Duration::ZERO) {
                Key::Char('f' | 'F') if asked => return Ok(None),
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
        return Ok(Some(found.swap_remove(index)));
    }
    let only = found.remove(0);
    ui.answered("Device", &format!("{} · {}", brief(&only.name()), only.runs()));
    Ok(Some(only))
}

/// A device's name without its variant in brackets.
pub fn brief(name: &str) -> &str {
    name.split(" (").next().unwrap_or(name)
}
