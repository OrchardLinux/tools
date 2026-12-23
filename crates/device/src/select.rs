//! Picking exactly one device from what is connected: the one selector
//! every command that works on one device takes (`--device BOARD`,
//! `--location`, `--ecid`), and the one step that turns what matches into
//! that device ([`Selector::choose`]): the only match, the person's choice
//! where several match and someone is at a terminal, else an error that
//! says how to name one.
use crate::deadline::Deadline;
use crate::usb;
use orchard_boards::catalog::{Board, Catalog};
use orchard_cache::{Code, Error, Result};
use orchard_usb::{Device, Discovery, Mode};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// What the user asked for. Empty fields match anything.
#[derive(Debug, Clone, Default)]
pub struct Selector {
    pub ecid: Option<String>,
    pub location: Option<String>,
    pub mode: Option<Mode>,
    /// Only devices of this board (`--device`, as `orchard devices` names
    /// them): known by their chip and board numbers, the board an Orchard
    /// system's serial names, or MediaTek's boot ROM's one board.
    pub board: Option<String>,
    /// How boards are known and how several matches are chosen from.
    pub hooks: Hooks,
}

/// Asks the person which of several devices: the index of the one chosen,
/// None when they left.
pub type Picker = Arc<dyn Fn(&[Device]) -> Option<usize> + Send + Sync>;

/// What a selector needs from the command line around it.
#[derive(Clone, Default)]
pub struct Hooks {
    /// The board data, opened once when a board is first looked up.
    catalog: Option<Arc<(Box<dyn Fn() -> Option<Catalog> + Send + Sync>, OnceLock<Option<Catalog>>)>>,
    /// Where someone is at a terminal: asks which device.
    pub pick: Option<Picker>,
    /// Asks a device running iOS for its ECID and product type (lockdown),
    /// which its USB descriptors don't say: its board and `--ecid` match by
    /// them.
    pub ios: Option<Told>,
}

/// What a device running iOS says when asked: its ECID and product type.
pub type Told = Arc<dyn Fn(&Device) -> (Option<String>, Option<String>) + Send + Sync>;

impl Hooks {
    /// Hooks that open the board data with `open` (once, when needed) and
    /// ask with `pick`.
    pub fn new(open: impl Fn() -> Option<Catalog> + Send + Sync + 'static, pick: Option<Picker>) -> Hooks {
        Hooks { catalog: Some(Arc::new((Box::new(open), OnceLock::new()))), pick, ios: None }
    }

    /// The same, asking devices running iOS with `ios`.
    pub fn asking(mut self, ios: Told) -> Hooks {
        self.ios = Some(ios);
        self
    }

    /// What a device running iOS said when asked; nothing for others.
    fn told(&self, d: &Device) -> (Option<String>, Option<String>) {
        match (&self.ios, d.mode) {
            (Some(ask), Mode::Normal) => ask(d),
            _ => (None, None),
        }
    }

    /// The board data, where there is any.
    pub fn catalog(&self) -> Option<&Catalog> {
        let (open, opened) = &**self.catalog.as_ref()?;
        opened.get_or_init(open).as_ref()
    }
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks").field("catalog", &self.catalog.is_some()).field("pick", &self.pick.is_some()).field("ios", &self.ios.is_some()).finish()
    }
}

/// What [`Selector::choose`] found among the candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The index of the one meant.
    One(usize),
    /// None of them.
    Nothing,
    /// This many, and nobody to ask.
    Several(usize),
}

/// The device the person chose this run, by its USB location: a command
/// that looks again (another step, a mode change) takes it without asking.
static CHOSEN: Mutex<Option<String>> = Mutex::new(None);

/// What the hint for several devices says to name one with.
pub const NAME_ONE: &str = "choose one with --device BOARD, --location or --ecid (orchard devices lists them)";

/// A listed device's board, from what it shows without being asked: its
/// chip and board numbers (DFU, recovery mode, Pongo), the product type it
/// said when asked (`model`, iOS), the board an Orchard system's serial
/// names (`BOARD:`), or for MediaTek's boot ROM, which names nothing
/// unasked, the one board of the data that starts from it.
pub fn board_of(catalog: &Catalog, device: &Device, model: Option<&str>) -> Option<Board> {
    let hex = |s: &Option<String>| s.as_deref().and_then(|s| u32::from_str_radix(s, 16).ok());
    let numbers = || catalog.board_for(hex(&device.identity.chip)?, hex(&device.identity.board_id)?).ok();
    numbers()
        .or_else(|| catalog.board_for_product(model?).ok())
        .or_else(|| catalog.board_reported(device.identity.board.as_deref()?).ok())
        .or_else(|| matches!(device.mode, Mode::Brom | Mode::Preloader).then(|| download_mode_board(catalog)).flatten())
}

/// The one board of the data that starts from MediaTek's boot ROM, if only
/// one does: asking the boot ROM which chip it is would hold it there.
fn download_mode_board(catalog: &Catalog) -> Option<Board> {
    let mut boards = catalog.boards().ok()?.into_iter().filter_map(|n| catalog.board(&n).ok()).filter(|b| catalog.board_chip(b).is_ok_and(|chip| chip.brom.is_some()));
    match (boards.next(), boards.next()) {
        (Some(board), None) => Some(board),
        _ => None,
    }
}

impl Selector {
    pub fn matches(&self, d: &Device) -> bool {
        self.matches_with(d, crate::units::unit_of)
    }

    /// Whether a device or board flag names the device: without one, a
    /// command may take the surrounding session's device.
    pub fn named(&self) -> bool {
        self.ecid.is_some() || self.location.is_some() || self.board.is_some()
    }

    /// The board a device is of, as far as it shows: by the board data, else
    /// the board an Orchard system's serial names.
    pub fn board_of(&self, d: &Device) -> Option<String> {
        match self.hooks.catalog() {
            Some(catalog) => {
                let model = match d.identity.chip.is_some() {
                    true => None,
                    false => self.hooks.told(d).1,
                };
                board_of(catalog, d, model.as_deref()).map(|b| b.name)
            }
            None => None,
        }
        .or_else(|| d.identity.board.as_deref().map(|b| b.rsplit(',').next().unwrap_or(b).to_owned()))
    }

    /// As [`Selector::matches`], with `unit_of` giving the unit an ECID
    /// belongs to: a device that names no ECID (m1n1, an Orchard system)
    /// matches by that unit.
    pub fn matches_with(&self, d: &Device, unit_of: impl Fn(&str) -> Option<String>) -> bool {
        // Typed in hex, or in decimal as ideviceinfo prints it.
        self.ecid.as_deref().is_none_or(|typed| match d.identity.ecid.clone().or_else(|| self.hooks.told(d).0).as_deref() {
            Some(own) => orchard_usb::ecid_named(own, typed),
            None => d.identity.unit.is_some() && orchard_usb::ecid_keys(typed).iter().any(|key| d.identity.unit == unit_of(&normalize_ecid(key))),
        }) && self.location.as_ref().is_none_or(|l| *l == d.location)
            && self.mode.is_none_or(|m| m == d.mode)
            && self.board.as_deref().is_none_or(|wanted| self.board_of(d).is_some_and(|b| b.eq_ignore_ascii_case(wanted)))
    }

    /// The one device of `candidates` meant: the only one; where several
    /// are, the one the person chose earlier this run, else the one they
    /// choose now (where someone is at a terminal), else [`Choice::Several`].
    /// An error when they leave the question without choosing.
    pub fn choose(&self, candidates: &[&Device]) -> Result<Choice> {
        match candidates.len() {
            0 => return Ok(Choice::Nothing),
            1 => return Ok(Choice::One(0)),
            _ => {}
        }
        let mut chosen = CHOSEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = chosen.as_deref().and_then(|at| candidates.iter().position(|d| d.location == at)) {
            return Ok(Choice::One(i));
        }
        let Some(pick) = &self.hooks.pick else { return Ok(Choice::Several(candidates.len())) };
        let listed: Vec<Device> = candidates.iter().map(|d| (*d).clone()).collect();
        match pick(&listed) {
            Some(i) if i < listed.len() => {
                *chosen = Some(listed[i].location.clone());
                Ok(Choice::One(i))
            }
            _ => Err(Error::new(Code::Ambiguous, "no device was chosen").hint(NAME_ONE)),
        }
    }
}

/// All devices that match.
pub fn matching(discovery: &mut impl Discovery, selector: &Selector) -> Result<Vec<Device>> {
    let devices = discovery.list().map_err(usb::error)?;
    crate::units::learn(&devices);
    Ok(devices
        .into_iter()
        .filter(|d| selector.matches(d))
        .collect())
}

/// The one device that matches, or an error that says what to narrow down.
pub fn one(discovery: &mut impl Discovery, selector: &Selector) -> Result<Device> {
    let mut found = matching(discovery, selector)?;
    let choice = selector.choose(&found.iter().collect::<Vec<_>>())?;
    match choice {
        Choice::One(i) => Ok(found.swap_remove(i)),
        Choice::Nothing => Err(Error::new(Code::NoDevice, "no matching device connected")),
        Choice::Several(n) => Err(Error::new(Code::Ambiguous, format!("{n} devices match")).hint(NAME_ONE)),
    }
}

/// The selector for a command that starts a system on a device: without a
/// device flag, a device that already runs Linux is not what it means.
/// When exactly one other device matches, the selector is narrowed to that
/// one; otherwise it stays as it is, and choosing the device says what is
/// ambiguous or missing.
pub fn to_start(discovery: &mut impl Discovery, selector: &Selector) -> Result<Selector> {
    if selector.ecid.is_some() || selector.location.is_some() {
        return Ok(selector.clone());
    }
    let found = matching(discovery, selector)?;
    let mut waiting = found.iter().filter(|d| d.mode != Mode::Linux);
    match (waiting.next(), waiting.next()) {
        (Some(only), None) if found.len() > 1 => Ok(Selector {
            location: Some(only.location.clone()),
            ..selector.clone()
        }),
        _ => Ok(selector.clone()),
    }
}

/// How often the connected devices are looked at while waiting.
pub(crate) const POLL: Duration = Duration::from_millis(50);

/// Waits until exactly one device matches. Several matching devices are an
/// error at once: waiting would not tell them apart.
pub fn wait_one(
    discovery: &mut impl Discovery,
    selector: &Selector,
    deadline: &Deadline,
) -> Result<Device> {
    loop {
        match one(discovery, selector) {
            Err(e) if e.code == Code::NoDevice => {}
            found => return found,
        }
        deadline
            .sleep(POLL)
            .map_err(|_| Error::new(Code::Timeout, "no matching device showed up in time"))?;
    }
}

/// An ECID as 16 lowercase hex digits, whatever spelling it came in.
pub(crate) fn normalize_ecid(ecid: &str) -> String {
    let hex = ecid.trim_start_matches("0x").to_ascii_lowercase();
    format!("{:0>16}", hex.trim_start_matches('0'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_usb::Identity;

    #[test]
    fn an_ecid_finds_its_unit_in_m1n1_and_nothing_else() {
        let unit = |e: &str| (e == normalize_ecid("1a2b3c4d5e")).then(|| "0895c8107f0a".to_owned());
        let selector = Selector { ecid: Some("1a2b3c4d5e".into()), ..Selector::default() };
        let m1n1 = |id: &str| Device {
            mode: Mode::M1n1,
            system: None,
            location: "0x2100000".into(),
            address: 0,
            product: None,
            identity: Identity { unit: Some(id.into()), ..Identity::default() },
            approval_pending: false,
        };
        assert!(selector.matches_with(&m1n1("0895c8107f0a"), unit));
        assert!(!selector.matches_with(&m1n1("111111111111"), unit));
        assert!(!Selector { ecid: Some("99".into()), ..Selector::default() }.matches_with(&m1n1("0895c8107f0a"), unit));
    }

    struct Fake(Vec<Device>);

    impl Discovery for Fake {
        fn list(&mut self) -> std::result::Result<Vec<Device>, orchard_usb::Error> {
            Ok(self.0.clone())
        }
    }

    fn device(location: &str, mode: Mode, ecid: &str) -> Device {
        Device {
            approval_pending: false,
            mode,
            system: None,
            location: location.into(),
            address: 1,
            product: None,
            identity: Identity {
                ecid: Some(ecid.into()),
                ..Identity::default()
            },
        }
    }

    fn two() -> Fake {
        Fake(vec![
            device("0x100000", Mode::Dfu, "0000000000000001"),
            device("0x200000", Mode::Recovery, "00000000000000ab"),
        ])
    }

    #[test]
    fn two_devices_need_a_selector() {
        let e = one(&mut two(), &Selector::default()).unwrap_err();
        assert_eq!(e.code, Code::Ambiguous);
    }

    #[test]
    fn ecid_matches_in_any_spelling() {
        let s = Selector {
            ecid: Some("0xAB".into()),
            ..Selector::default()
        };
        assert_eq!(one(&mut two(), &s).unwrap().location, "0x200000");
        // 0xab in decimal, as ideviceinfo prints a UniqueChipID.
        let s = Selector { ecid: Some("171".into()), ..Selector::default() };
        assert_eq!(one(&mut two(), &s).unwrap().location, "0x200000");
    }

    #[test]
    fn waiting_returns_the_device_once_it_is_there() {
        /// Empty for the first calls, then the two devices.
        struct Late(u32);
        impl Discovery for Late {
            fn list(&mut self) -> std::result::Result<Vec<Device>, orchard_usb::Error> {
                self.0 = self.0.saturating_sub(1);
                Ok(if self.0 > 0 { vec![] } else { two().0 })
            }
        }
        let recovery = Selector {
            mode: Some(Mode::Recovery),
            ..Selector::default()
        };
        let long = Deadline::after(Duration::from_secs(5));
        let found = wait_one(&mut Late(3), &recovery, &long).unwrap();
        assert_eq!(found.location, "0x200000");

        // Two matches do not wait for the deadline.
        let e = wait_one(&mut two(), &Selector::default(), &long).unwrap_err();
        assert_eq!(e.code, Code::Ambiguous);

        let short = Deadline::after(Duration::from_millis(120));
        let e = wait_one(&mut Late(u32::MAX), &recovery, &short).unwrap_err();
        assert_eq!(e.code, Code::Timeout);
    }

    #[test]
    fn a_device_that_runs_linux_is_not_one_to_start() {
        let linux = device("0x300000", Mode::Linux, "00000000000000c3");
        // One device waits in DFU mode, another already runs Linux.
        let dfu = device("0x100000", Mode::Dfu, "0000000000000001");
        let mut both = Fake(vec![linux.clone(), dfu]);
        let chosen = to_start(&mut both, &Selector::default()).unwrap();
        assert_eq!(one(&mut both, &chosen).unwrap().location, "0x100000");
        // The same with one in m1n1.
        let m1n1 = device("0x200000", Mode::M1n1, "00000000000000ab");
        let mut both = Fake(vec![m1n1, linux.clone()]);
        let chosen = to_start(&mut both, &Selector::default()).unwrap();
        assert_eq!(one(&mut both, &chosen).unwrap().mode, Mode::M1n1);

        // Two that wait are still two to choose from.
        let mut three = Fake(vec![two().0[0].clone(), two().0[1].clone(), linux.clone()]);
        let chosen = to_start(&mut three, &Selector::default()).unwrap();
        assert_eq!(one(&mut three, &chosen).unwrap_err().code, Code::Ambiguous);
        // A device that is named is the one meant, Linux or not.
        let named = Selector {
            location: Some("0x300000".into()),
            ..Selector::default()
        };
        let chosen = to_start(&mut three, &named).unwrap();
        assert_eq!(one(&mut three, &chosen).unwrap().mode, Mode::Linux);
        // The only device connected is looked at as it is, so the command
        // can say what it found.
        let mut alone = Fake(vec![linux]);
        let chosen = to_start(&mut alone, &Selector::default()).unwrap();
        assert_eq!(one(&mut alone, &chosen).unwrap().mode, Mode::Linux);
    }

    #[test]
    fn a_board_names_only_its_devices() {
        let mut tablet = device("0x100000", Mode::Linux, "00000000000000c3");
        tablet.identity.board = Some("j71b".into());
        let mut stick = device("0x200000", Mode::Linux, "0000000000000001");
        stick.identity.board = Some("amzn,amazon-tank".into());
        let mut both = Fake(vec![tablet.clone(), stick.clone()]);
        // Without board data: the board a serial names, its vendor left out.
        let board = |b: &str| Selector { board: Some(b.into()), ..Selector::default() };
        assert_eq!(one(&mut both, &board("J71B")).unwrap().location, "0x100000");
        assert_eq!(one(&mut both, &board("n42")).unwrap_err().code, Code::NoDevice);
        let e = one(&mut both, &Selector::default()).unwrap_err();
        assert_eq!((e.code, e.hint.as_deref()), (Code::Ambiguous, Some(NAME_ONE)));
        assert!(board("tank").named() && !Selector::default().named());
        // With orchard's data: the stick's compatible is its board, tank,
        // and a device in DFU mode is known by its chip and board numbers.
        let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let catalog = Catalog::open(std::path::Path::new(&dir)).unwrap();
        let j71b = catalog.board("j71b").unwrap();
        let mut dfu = device("0x300000", Mode::Dfu, "00000000000000ab");
        dfu.identity.chip = Some(format!("{:04x}", j71b.chip));
        dfu.identity.board_id = Some(format!("{:02x}", j71b.board));
        let dir = std::path::PathBuf::from(dir);
        let data = |b: &str| {
            let dir = dir.clone();
            Selector { board: Some(b.into()), hooks: Hooks::new(move || Catalog::open(&dir).ok(), None), ..Selector::default() }
        };
        let mut three = Fake(vec![tablet, stick, dfu]);
        assert_eq!(one(&mut three, &data("tank")).unwrap().location, "0x200000");
        assert_eq!(one(&mut three, &data("amazon-tank")).unwrap_err().code, Code::NoDevice);
        let tablets = matching(&mut three, &data("j71b")).unwrap();
        assert_eq!(tablets.iter().map(|d| d.location.as_str()).collect::<Vec<_>>(), ["0x100000", "0x300000"]);
        let dfu_only = Selector { mode: Some(Mode::Dfu), ..data("j71b") };
        assert_eq!(one(&mut three, &dfu_only).unwrap().location, "0x300000");
    }

    #[test]
    fn mode_narrows() {
        let s = Selector {
            mode: Some(Mode::Dfu),
            ..Selector::default()
        };
        assert_eq!(one(&mut two(), &s).unwrap().location, "0x100000");
    }
}
