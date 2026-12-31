use crate::args::{DevicesArgs, Global};
use crate::output::{Output, Report};
use crate::table::{self, Cell, Style};
use orchard_cache::Result;
use orchard_device::deadline::Deadline;
use orchard_device::select;
use orchard_device::session::Session;
use orchard_runtime::lockdown::{self, Answers};
use orchard_runtime::usbmux;
use orchard_usb::{Device, Host, Mode};
use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Serialize)]
struct Devices {
    devices: Vec<Row>,
    /// Whether the user narrowed the list with a mode or device flag.
    #[serde(skip)]
    filtered: bool,
}

#[derive(Serialize, Clone)]
struct Row {
    #[serde(flatten)]
    device: Device,
    /// The board from the orchard data, when data is set and it matches.
    board: Option<String>,
    /// What the device is called, such as "iPad (6th generation)", when its
    /// board is known.
    name: Option<String>,
    /// Its product type, such as `iPad7,5`, which a device running iOS says
    /// when it is asked.
    model: Option<String>,
    /// The serial port to open for a console: a Linux system's, m1n1's proxy.
    serial_port: Option<String>,
    /// It runs Apple's restore ramdisk, not iOS (the resize from DFU mode).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    ramdisk: bool,
}

impl Report for Devices {
    fn human(&self) -> Vec<u8> {
        if self.devices.is_empty() {
            let text: &[u8] = if self.filtered {
                b"No matching device.\n"
            } else {
                b"No device in DFU, recovery, Pongo, m1n1 or Linux mode.\n"
            };
            return text.to_vec();
        }
        // The system and board columns appear only when a device has one.
        let systems = self.devices.iter().any(|r| r.device.system.is_some());
        let boards = self.devices.iter().any(|r| r.board.is_some());
        let pwned = self
            .devices
            .iter()
            .any(|r| r.device.identity.pwned.is_some());
        // The boot ROM's numbers only where a listed device has them (a Fire
        // TV Stick or a Linux system shows none of them).
        let chips = self.devices.iter().any(|r| r.device.identity.chip.is_some());
        let board_ids = self.devices.iter().any(|r| r.device.identity.board_id.is_some());
        let ecids = self.devices.iter().any(|r| r.device.identity.ecid.is_some());
        let mut headers = vec!["Mode"];
        if systems {
            headers.push("System");
        }
        headers.push("Location");
        for (shown, header) in [(chips, "CPID"), (board_ids, "BDID"), (ecids, "ECID")] {
            if shown {
                headers.push(header);
            }
        }
        if pwned {
            headers.push("Pwned");
        }
        if boards {
            headers.push("Board");
        }
        let ports = self.devices.iter().any(|r| r.serial_port.is_some());
        if ports {
            headers.push("Serial port");
        }
        // What it is called where its board is known, else what USB says.
        headers.push("Device");
        // macOS holds a device back until its accessory prompt is answered.
        let held: Vec<Row> = self
            .devices
            .iter()
            .cloned()
            .map(|mut r| {
                if r.device.approval_pending {
                    let shown = r.name.clone().or_else(|| r.device.product.clone()).unwrap_or_else(|| "device".into());
                    r.name = Some(format!("{shown} (click Allow on this Mac)"));
                } else if r.device.mode == Mode::Normal && r.model.is_none() && !r.ramdisk {
                    // On USB, but iOS has not said yet which device it is.
                    let shown = r.device.product.clone().unwrap_or_else(|| "device".into());
                    r.name = Some(format!("{shown} (still starting)"));
                }
                r
            })
            .collect();
        let rows: Vec<Vec<Cell>> = held
            .iter()
            .map(|Row { device: d, board, serial_port, name, ramdisk, .. }| {
                let id = &d.identity;
                let mut row = vec![Cell::mode(if *ramdisk { "ramdisk" } else { d.mode.as_str() })];
                if systems {
                    let system = d.system.map(|s| s.as_str());
                    row.push(Cell::optional(system, Style::Mode));
                }
                row.push(Cell::number(&d.location));
                for (shown, value) in [(chips, &id.chip), (board_ids, &id.board_id), (ecids, &id.ecid)] {
                    if shown {
                        row.push(Cell::optional(value.as_deref(), Style::Number));
                    }
                }
                if pwned {
                    row.push(Cell::optional(id.pwned.as_deref(), Style::Mode));
                }
                if boards {
                    row.push(Cell::optional(board.as_deref(), Style::Board));
                }
                if ports {
                    row.push(Cell::optional(serial_port.as_deref(), Style::Plain));
                }
                // What it is called, where that is known: USB itself only
                // says "iPhone" or "iPad".
                row.push(Cell::optional(name.as_deref().or(d.product.as_deref()), Style::Plain));
                row
            })
            .collect();
        format!("{}\n", table::render(&headers, &rows)).into_bytes()
    }
}

pub fn run(global: &Global, args: &DevicesArgs) -> Result<Output> {
    let selector = global.selector(args.mode.map(Into::into));
    let filtered =
        selector.mode.is_some() || selector.ecid.is_some() || selector.location.is_some();
    let devices = select::matching(&mut Host, &selector)?;
    report(global, devices, filtered)
}

/// Waits for the one device the flags choose to be in `mode`, and shows it.
pub fn wait(global: &Global, mode: Mode, timeout: Duration) -> Result<Output> {
    let selector = global.selector(Some(mode));
    // Inside a session and without a device flag, the device to wait for
    // is the session's.
    if selector.ecid.is_none() && selector.location.is_none() {
        if let Some(session) = Session::resume(Host, mode, timeout)? {
            return report(global, vec![session.device().clone()], true);
        }
    }
    let deadline = Deadline::after(timeout);
    let device = select::wait_one(&mut Host, &selector, &deadline)?;
    report(global, vec![device], true)
}

/// How long a device running iOS gets to say who it is. One that answers
/// takes a few milliseconds and ends the wait. One unlocked for the first
/// time since its start is on USB before its services answer: by 0.1 s
/// in one start of an iPad 6, by 3.7 s in another.
pub(crate) const ASKING: Duration = Duration::from_secs(5);

/// The same for one that was already waited for that long in this run.
pub(crate) const BRIEFLY: Duration = Duration::from_millis(300);

/// The pause before a device that gave no answer is asked again.
const AGAIN: Duration = Duration::from_millis(100);

/// Asks every device running iOS for its product type and ECID, all at
/// once and again until each has answered, and returns what came back
/// within [`ASKING`], by UDID. It reads two values of the device and changes
/// nothing on it.
pub(crate) fn ask(devices: &[Device]) -> HashMap<String, Told> {
    ask_for(devices, ASKING)
}

/// [`ask`], for at most `patience`.
pub(crate) fn ask_for(devices: &[Device], patience: Duration) -> HashMap<String, Told> {
    ask_within(devices, patience, |udid| {
        let socket = std::path::Path::new(usbmux::SOCKET);
        match lockdown::ask(socket, udid) {
            // iOS that keeps its product type to itself is not ready yet.
            Ok(answers) => answers.product.is_some().then_some(Told::Ios(answers)),
            Err(_) => orchard_runtime::ramdisk_access::is_ramdisk(socket, udid).then_some(Told::Ramdisk),
        }
    })
}

/// [`ask_for`], with `question` asking one device.
fn ask_within(devices: &[Device], patience: Duration, question: impl Fn(&str) -> Option<Told> + Clone + Send + 'static) -> HashMap<String, Told> {
    let (sender, answers) = std::sync::mpsc::channel();
    let until = Instant::now() + patience;
    let mut asked = 0;
    for udid in devices.iter().filter(|d| d.mode == Mode::Normal).filter_map(|d| d.identity.udid.clone()) {
        asked += 1;
        let (sender, question) = (sender.clone(), question.clone());
        std::thread::spawn(move || loop {
            if let Some(said) = question(&udid) {
                let _ = sender.send((udid, said));
                return;
            }
            if Instant::now() + AGAIN >= until {
                return;
            }
            std::thread::sleep(AGAIN);
        });
    }
    drop(sender);
    let mut told = HashMap::new();
    while told.len() < asked {
        match answers.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((udid, said)) => drop(told.insert(udid, said)),
            Err(_) => break,
        }
    }
    told
}

/// What a device said when asked: iOS answers about itself, Apple's restore
/// ramdisk only that it is one.
pub(crate) enum Told {
    Ios(Answers),
    Ramdisk,
}

/// A device with what it said about itself: its ECID where USB gave none,
/// its product type, and whether it runs the restore ramdisk.
pub(crate) fn with_answers(mut device: Device, told: &HashMap<String, Told>) -> (Device, Option<String>, bool) {
    let said = device.identity.udid.as_ref().and_then(|udid| told.get(udid));
    let ramdisk = matches!(said, Some(Told::Ramdisk));
    let said = match said {
        Some(Told::Ios(answers)) => Some(answers),
        _ => None,
    };
    if device.identity.ecid.is_none() {
        device.identity.ecid = said.and_then(|s| s.ecid.clone());
    }
    let model = said.and_then(|s| s.product.clone());
    (device, model, ramdisk)
}

fn report(global: &Global, devices: Vec<Device>, filtered: bool) -> Result<Output> {
    // Board names only from data already here: listing devices never downloads.
    let catalog = super::pick::catalog(global.data.as_deref(), global.cache.as_deref());
    let ports = orchard_usb::serial_ports(&devices);
    let told = ask(&devices);
    let devices = devices
        .into_iter()
        .zip(ports)
        .map(|(device, port)| {
            let (device, model, ramdisk) = with_answers(device, &told);
            let board = catalog.as_ref().and_then(|c| select::board_of(c, &device, model.as_deref()));
            let (name, board) = (board.as_ref().map(|b| b.display_name.clone()), board.map(|b| b.name));
            Row { device, board, name, model, serial_port: port.map(|p| p.display().to_string()), ramdisk }
        })
        .collect();
    Ok(Devices { devices, filtered }.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_usb::{Identity, System};

    fn row(mode: Mode, system: Option<System>, serial: &str, board: Option<&str>) -> Row {
        Row {
            device: Device {
                approval_pending: false,
                mode,
                system,
                location: "0x100000".into(),
                address: 1,
                product: None,
                identity: Identity::parse(serial),
            },
            board: board.map(str::to_owned),
            name: None,
            model: None,
            serial_port: None,
            ramdisk: false,
        }
    }

    #[test]
    fn a_device_running_ios_is_known_by_what_it_says() {
        let mut phone = row(Mode::Normal, None, "", None).device;
        phone.identity = Identity::from_udid("00008030-001A2B3C4D5E6F70");
        phone.product = Some("iPhone".into());
        let udid = phone.identity.udid.clone().unwrap();
        let mut told = HashMap::new();
        told.insert(udid.clone(), Told::Ios(Answers { ecid: Some("1a2b3c4d5e6f70".into()), product: Some("iPhone9,3".into()), version: None, build: None, password_protected: None }));
        let (known, model, ramdisk) = with_answers(phone.clone(), &told);
        assert_eq!(model.as_deref(), Some("iPhone9,3"));
        assert!(known.identity.ecid.is_some() && !ramdisk);
        // One that has not answered stays as USB shows it.
        let (unknown, model, _) = with_answers(phone.clone(), &HashMap::new());
        assert_eq!((model, unknown.identity.ecid.clone()), (None, phone.identity.ecid.clone()));
        // One in Apple's restore ramdisk is listed as that.
        let mut told = HashMap::new();
        told.insert(udid, Told::Ramdisk);
        let (device, model, ramdisk) = with_answers(phone.clone(), &told);
        assert!(ramdisk && model.is_none());
        let listed = Row { device, board: None, name: None, model: None, serial_port: None, ramdisk };
        let text = String::from_utf8(Devices { devices: vec![listed], filtered: false }.human()).unwrap();
        assert!(text.contains("ramdisk") && !text.contains("normal"), "{text}");
        // The name stands where the product was; nothing but that changes.
        let named = Row { device: known, board: Some("d10".into()), name: Some("iPhone 7".into()), model: Some("iPhone9,3".into()), serial_port: None, ramdisk: false };
        let text = String::from_utf8(Devices { devices: vec![named], filtered: false }.human()).unwrap();
        assert!(text.contains("iPhone 7") && text.contains("d10"), "{text}");
        // With no device running iOS nobody is asked, and nothing is waited for.
        let started = Instant::now();
        assert!(ask(&[row(Mode::Dfu, None, "CPID:8010 BDID:0C ECID:1", None).device]).is_empty());
        assert!(started.elapsed() < ASKING);
    }

    #[test]
    fn a_device_that_is_still_starting_is_asked_again_and_said_so() {
        let mut ipad = row(Mode::Normal, None, "", None).device;
        ipad.identity = Identity::from_udid("00008030-001A2B3C4D5E6F70");
        ipad.product = Some("iPad".into());
        let udid = ipad.identity.udid.clone().unwrap();
        // It answers the third time it is asked, and that ends the wait.
        let times = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let started = Instant::now();
        let told = ask_within(std::slice::from_ref(&ipad), Duration::from_secs(60), {
            let times = times.clone();
            move |_| (times.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2).then(|| Told::Ios(Answers { product: Some("iPad7,5".into()), ..Answers::default() }))
        });
        assert!(told.contains_key(&udid) && started.elapsed() < Duration::from_secs(30));
        assert_eq!(times.load(std::sync::atomic::Ordering::SeqCst), 3);
        // One that never does ends the wait too, and the table says why its
        // ECID and board are missing.
        let told = ask_within(std::slice::from_ref(&ipad), Duration::from_millis(50), |_| None);
        assert!(told.is_empty());
        let (device, model, ramdisk) = with_answers(ipad, &told);
        let table = text(vec![Row { device, board: None, name: None, model, serial_port: None, ramdisk }]);
        assert!(table.contains("iPad (still starting)"), "{table}");
    }

    #[test]
    fn a_serial_port_gets_its_column() {
        let mut linux = row(Mode::Linux, Some(System::Ram), "", None);
        linux.serial_port = Some("/dev/cu.usbmodem1".into());
        let devices = Devices { devices: vec![linux, row(Mode::Dfu, None, "CPID:8010 BDID:0C ECID:1", None)], filtered: false };
        let json = serde_json::to_value(&devices).unwrap();
        assert_eq!(json["devices"][0]["serial_port"], "/dev/cu.usbmodem1");
        assert!(json["devices"][1]["serial_port"].is_null());
        let table = String::from_utf8(devices.human()).unwrap();
        assert!(table.contains("│ Serial port       │ Device │"));
        assert!(table.contains("│ /dev/cu.usbmodem1 │"));
    }

    fn text(devices: Vec<Row>) -> String {
        report(devices, false)
    }

    fn report(devices: Vec<Row>, filtered: bool) -> String {
        String::from_utf8(Devices { devices, filtered }.human()).unwrap()
    }

    #[test]
    fn columns_follow_what_the_devices_have() {
        let dfu = || row(Mode::Dfu, None, "CPID:8010 BDID:0C ECID:1", Some("j1"));
        let plain = text(vec![row(Mode::Dfu, None, "CPID:8010 BDID:0C ECID:1", None)]);
        assert!(plain.contains("│ Mode │ Location │ CPID │ BDID │ ECID │ Device │"));
        assert!(plain.contains("│ dfu  │ 0x100000 │ 8010 │ 0c   │ 1    │ —      │"));

        let full = text(vec![
            dfu(),
            row(Mode::Linux, Some(System::Installed), "", Some("j2")),
        ]);
        assert!(full.contains("│ Mode  │ System    │ Location │ CPID │ BDID │ ECID │ Board │"));
        assert!(full.contains("│ dfu   │ —         │ 0x100000 │ 8010 │ 0c   │ 1    │ j1    │"));
        assert!(full.contains("│ linux │ installed │ 0x100000 │ —    │ —    │ —    │ j2    │"));
    }

    #[test]
    fn a_pwned_device_shows_its_marker() {
        let table = text(vec![
            row(
                Mode::Dfu,
                None,
                "CPID:8942 BDID:00 ECID:2 PWND:[checkm8]",
                None,
            ),
            row(Mode::Dfu, None, "CPID:8010 BDID:0C ECID:1", None),
        ]);
        assert!(table.contains("│ ECID │ Pwned   │ Device │"));
        assert!(table.contains("│ 2    │ checkm8 │"));
        assert!(table.contains("│ 1    │ —       │"));
    }

    #[test]
    fn the_fire_tv_stick_is_named_in_every_mode_and_shows_only_its_columns() {
        let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let catalog = orchard_boards::catalog::Catalog::open(std::path::Path::new(&dir)).unwrap();
        // Its install system (its serial as orchard's install boot writes it),
        // and the boot ROM, which says nothing of itself.
        let install = row(Mode::Linux, Some(System::Install), "ECID:818ab817bda5 BOOT:1 BOARD:amzn,amazon-tank", None).device;
        let brom = row(Mode::Brom, None, "", None).device;
        for device in [install, brom] {
            let board = select::board_of(&catalog, &device, None).expect("tank");
            assert_eq!((board.name.as_str(), board.display_name.as_str()), ("tank", "Fire TV Stick (2nd generation)"));
        }
        let named = |mode, system, serial| Row { name: Some("Fire TV Stick (2nd generation)".into()), ..row(mode, system, serial, Some("tank")) };
        let table = text(vec![named(Mode::Linux, Some(System::Install), "ECID:818ab817bda5 BOARD:amzn,amazon-tank"), named(Mode::Brom, None, "")]);
        assert!(table.contains("│ Mode  │ System  │ Location │ ECID         │ Board │ Device                         │"), "{table}");
        assert!(table.contains("│ brom  │ —       │ 0x100000 │ —            │ tank  │ Fire TV Stick (2nd generation) │"), "{table}");
        assert!(!table.contains("CPID") && !table.contains("BDID"), "{table}");
    }

    #[test]
    fn no_devices() {
        assert_eq!(
            text(vec![]),
            "No device in DFU, recovery, Pongo, m1n1 or Linux mode.\n"
        );
        assert_eq!(report(vec![], true), "No matching device.\n");
    }

    #[test]
    fn json_keeps_board_name_and_board_id_apart() {
        let devices = vec![row(Mode::Dfu, None, "CPID:8010 BDID:0C", Some("j1"))];
        let json = serde_json::to_value(Devices {
            devices,
            filtered: false,
        })
        .unwrap();
        assert_eq!(json["devices"][0]["board"], "j1");
        assert_eq!(json["devices"][0]["board_id"], "0c");
        assert_eq!(json["devices"][0]["chip"], "8010");
    }
}
