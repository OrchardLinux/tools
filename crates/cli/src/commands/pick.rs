//! Choosing one device where several match: the question every command
//! that works on one device asks through its selector
//! ([`crate::args::Global::selector`]), as `orchard install` asks its own
//! questions. Each row names the device as `orchard devices` does, with
//! what it runs and where it is.
use super::term::{s, Span, Term, FG, MUTED, TITLE};
use orchard_boards::catalog::Catalog;
use orchard_boards::data::board_data;
use orchard_cache::store::Store;
use orchard_device::select::{self, Picker, Told};
use std::collections::HashMap;
use std::sync::Mutex;
use orchard_usb::{Device, Mode};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The hint under the list, as under install's questions.
pub const HINT: &str = "↑ ↓ choose · Enter go on · Esc leave";

/// The question above the list.
pub const QUESTION: &str = "Which device?";

/// The board data a listing names devices from, without downloading: the
/// data given, else the set the last install or start unpacked (orchard's
/// dev builds), else the old copy of orchard's main.
pub fn catalog(data: Option<&Path>, cache: Option<&Path>) -> Option<Catalog> {
    let dir = match data {
        Some(dir) => dir.to_owned(),
        None => {
            let store = Store::open(cache).ok()?;
            orchard_runtime::exec::newest_board_data(store.dir()).or_else(|| board_data::existing(None, &store))?
        }
    };
    Catalog::open(&dir).ok()
}

/// What a device runs or which mode it is in, as `orchard devices` shows it.
fn state(device: &Device) -> String {
    use orchard_usb::System;
    match (device.mode, device.system) {
        (Mode::Linux, Some(System::Ram)) => "RAM payload".to_owned(),
        (Mode::Linux, Some(system)) => format!("{} system", system.as_str()),
        (Mode::Linux, None) => "Linux".to_owned(),
        (Mode::Normal, _) => "iOS".to_owned(),
        (mode, _) => format!("{} mode", mode.as_str()),
    }
}

/// The rows of "Which device?": each device's name (`names`, by index, as
/// `orchard devices` names it; else what USB calls it), then what it runs
/// and its USB location.
pub fn rows(devices: &[Device], names: &[Option<String>]) -> Vec<Vec<Span>> {
    let named: Vec<String> = devices
        .iter()
        .enumerate()
        .map(|(i, d)| names.get(i).cloned().flatten().or_else(|| d.product.clone()).unwrap_or_else(|| "Device".into()))
        .collect();
    let width = named.iter().map(|n| n.chars().count()).max().unwrap_or(0);
    devices
        .iter()
        .zip(named)
        .map(|(d, name)| vec![s(format!("{name:<width$}   "), FG), s(format!("{} · {}", state(d), d.location), MUTED)])
        .collect()
}

/// The names `orchard devices` gives `devices`: the board data's, where
/// the board is known (iOS asked for its product type).
fn names(catalog: Option<&Catalog>, devices: &[Device]) -> Vec<Option<String>> {
    let Some(catalog) = catalog else {
        return vec![None; devices.len()];
    };
    let told = super::devices::ask(devices);
    devices
        .iter()
        .map(|d| {
            let (d, model, _) = super::devices::with_answers(d.clone(), &told);
            select::board_of(&catalog, &d, model.as_deref()).map(|b| b.display_name)
        })
        .collect()
}

/// Asks a device running iOS for its ECID and product type, and remembers
/// the answer for the run (lockdown: two values read, nothing changed on
/// it). One without an answer yet is asked again the next time, and waited
/// for only once: a command that looks for a device again and again goes on.
pub fn told() -> Told {
    type Known = HashMap<String, Option<(Option<String>, Option<String>)>>;
    let asked: Mutex<Known> = Mutex::new(HashMap::new());
    Arc::new(move |device: &Device| {
        let Some(udid) = device.identity.udid.clone() else { return (None, None) };
        let mut asked = asked.lock().unwrap_or_else(|e| e.into_inner());
        let patience = match asked.get(&udid) {
            Some(Some(known)) => return known.clone(),
            Some(None) => super::devices::BRIEFLY,
            None => super::devices::ASKING,
        };
        let told = super::devices::ask_for(std::slice::from_ref(device), patience);
        let answered = told.contains_key(&udid);
        let (device, model, _) = super::devices::with_answers(device.clone(), &told);
        let said = (device.identity.ecid, model);
        asked.insert(udid, answered.then(|| said.clone()));
        said
    })
}

/// The person's choice on the terminal, for the selector; the board data
/// in `data` (else found as `orchard devices` finds it) names the devices.
pub fn picker(data: Option<PathBuf>, cache: Option<PathBuf>) -> Picker {
    Arc::new(move |devices: &[Device]| {
        let catalog = catalog(data.as_deref(), cache.as_deref());
        let mut term = Term::beside();
        term.blank();
        term.line(vec![s(QUESTION, TITLE), s(format!("  {} are connected", devices.len()), MUTED)]);
        term.pick(&rows(devices, &names(catalog.as_ref(), devices)), 0, HINT)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_usb::{Identity, System};

    fn device(location: &str, mode: Mode, system: Option<System>, serial: &str, product: Option<&str>) -> Device {
        Device { approval_pending: false, mode, system, location: location.into(), address: 1, product: product.map(str::to_owned), identity: Identity::parse(serial) }
    }

    fn texts(rows: &[Vec<Span>]) -> Vec<String> {
        rows.iter().map(|r| r.iter().map(|(t, _)| t.as_str()).collect()).collect()
    }

    #[test]
    fn each_row_names_the_device_what_it_runs_and_where_it_is() {
        let devices = [
            device("0x1100000", Mode::Linux, Some(System::Installed), "BOARD:amzn,amazon-tank ID:818ab817bda5", Some("Omarchy A")),
            device("0x2100000", Mode::Linux, Some(System::Ram), "BOARD:j71b ID:2524c731c23e", Some("Orchard Linux")),
            device("0x3100000", Mode::Dfu, None, "CPID:8010 BDID:0C ECID:1", None),
        ];
        let names = [Some("Fire TV Stick (2nd generation)".to_owned()), Some("iPad 6 (Wi-Fi)".to_owned()), None];
        assert_eq!(
            texts(&rows(&devices, &names)),
            [
                "Fire TV Stick (2nd generation)   installed system · 0x1100000",
                "iPad 6 (Wi-Fi)                   RAM payload · 0x2100000",
                "Device                           dfu mode · 0x3100000",
            ]
        );
        // No board data: what USB calls them.
        assert_eq!(texts(&rows(&devices[..2], &[]))[0], "Omarchy A       installed system · 0x1100000");
    }

    #[test]
    fn every_one_device_command_takes_the_board_with_the_shared_device_flag() {
        use clap::Parser;
        let board = |given: &[&str]| crate::args::Cli::try_parse_from([&["orchard"], given].concat()).map(|cli| cli.global.selector(None).board);
        for given in [
            &["shell", "--device", "j71b"][..],
            &["--device", "j71b", "shell"],
            &["exec", "--device", "j71b", "--", "uname"],
            &["push", "a", "/tmp/a", "--device", "j71b"],
            &["pull", "/tmp/a", "a", "--device", "j71b"],
            &["ssh-access", "--device", "j71b"],
            &["kernel", "list", "--device", "j71b"],
            &["capture-adt", "--output", "x", "--device", "j71b"],
            &["devices", "--device", "j71b"],
            &["dfu", "--device", "j71b", "status"],
            &["recovery", "--device", "j71b", "getenv", "auto-boot"],
            &["resize", "--device", "j71b"],
            &["run", "--device", "j71b"],
            &["build", "--device", "j71b"],
            &["launch", "--device", "j71b"],
            &["install", "omarchy-a", "--device", "j71b"],
        ] {
            assert_eq!(board(given).map_err(|e| e.to_string()).unwrap().as_deref(), Some("j71b"), "{given:?}");
        }
        // One name for it: no --board.
        assert!(board(&["shell", "--board", "j71b"]).is_err());
        // --location and --ecid stay, beside it.
        let cli = crate::args::Cli::try_parse_from(["orchard", "shell", "--device", "tank", "--location", "0x1100000", "--ecid", "818ab817bda5"]).unwrap();
        let selector = cli.global.selector(None);
        assert_eq!((selector.board.as_deref(), selector.location.as_deref(), selector.ecid.as_deref()), (Some("tank"), Some("0x1100000"), Some("818ab817bda5")));
        // --json never asks: several matches stay an error.
        let cli = crate::args::Cli::try_parse_from(["orchard", "shell", "--json"]).unwrap();
        assert!(cli.global.selector(None).hooks.pick.is_none());
    }

    #[test]
    fn the_selector_takes_the_row_chosen_and_keeps_it_for_the_run() {
        use orchard_device::select::{Choice, Hooks, Selector};
        let devices = [
            device("0x91000000", Mode::Linux, Some(System::Installed), "BOARD:amzn,amazon-tank ID:818ab817bda5", None),
            device("0x92000000", Mode::Linux, Some(System::Installed), "BOARD:j71b ID:2524c731c23e", None),
        ];
        let both: Vec<&Device> = devices.iter().collect();
        // Nobody at a terminal: several, as before.
        assert_eq!(Selector::default().choose(&both).unwrap(), Choice::Several(2));
        // Esc: no device, and nothing remembered.
        let left = Selector { hooks: Hooks::new(|| None, Some(Arc::new(|_: &[Device]| None))), ..Selector::default() };
        assert_eq!(left.choose(&both).unwrap_err().message, "no device was chosen");
        // The second row chosen (↓ then Enter): that one, and again without asking.
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        let picker: Picker = Arc::new(move |listed: &[Device]| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(listed.len(), 2);
            Some(1)
        });
        let chooses = Selector { hooks: Hooks::new(|| None, Some(picker)), ..Selector::default() };
        assert_eq!(chooses.choose(&both).unwrap(), Choice::One(1));
        let reversed: Vec<&Device> = devices.iter().rev().collect();
        assert_eq!(chooses.choose(&reversed).unwrap(), Choice::One(0));
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        // One device is never asked about.
        assert_eq!(left.choose(&both[..1]).unwrap(), Choice::One(0));
    }
}
