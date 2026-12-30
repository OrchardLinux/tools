//! `orchard install` for a person at the terminal, step by step in the look
//! of `orchard resize` and on its parts: the device, the system, the way to
//! where it starts from, the account while it starts, the storage, and the
//! install. What the flags say is not asked. A script and --json go through
//! [`super::install::install`]'s own loop.
use super::account_step::{Ends, Form, Known};
use super::device_step::{brief, choose_or, Found};
use super::install::{self, Exit, InstallArgs};
use super::install_round::{self as round, Goal, Made, Round, Stuck, Turn};
use super::prompts::{numbered, spoken, Key, Placed, Ui, LEFT};
use super::storage::{all_of, Place};
use super::{dfu_steps, resize, samsung};
use crate::args::{DemoDfu, DemoInstall, DeviceArgs, Global};
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_flow::{for_device, Account, App, Channel, Device, Event, Flow, Helper, Layout, Link, Model, Options, OsVersion, Space, State, Version};
use orchard_runtime::disk_file::DiskFile;
use orchard_runtime::driver;
use orchard_runtime::release::{Platform, Receipt, Release};
use orchard_usb::{Mode, System};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The run was left or ended with its own last line.
const SAID: &str = "said on the terminal";
const LEAVE: &str = "Leave without installing?";

/// What was worked out before the terminal is taken over.
pub struct Given {
    /// The release index; empty for a system of orchard's list.
    pub index: String,
    /// The system was named, or its index was.
    pub named: Option<String>,
    pub asks_system: bool,
    pub password: Option<String>,
    pub pin: Option<String>,
    pub options: Options,
    pub platform: Option<Platform>,
    /// The platform and boards a kernel built here is for.
    pub kernel: Option<(String, Vec<String>)>,
    pub tools: Option<(bool, Receipt)>,
}

pub fn run(global: &Global, args: &InstallArgs, given: &Given) -> ExitCode {
    let ui = Ui::logged("orchard install", false, args.log.as_deref()).with(args.yes, args.wait);
    resize::end_on_interrupt();
    match steps(&ui, global, args, given) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if e.message != SAID {
                ui.failed(&e);
            }
            ExitCode::from(exit_of(&e) as u8)
        }
    }
}

/// A run that ends before its first step.
pub fn refused(args: &InstallArgs, e: Error) -> ExitCode {
    Ui::logged("orchard install", false, args.log.as_deref()).failed(&e);
    ExitCode::from(if orchard_build::was_interrupted() { Exit::Interrupted } else { exit_of(&e) } as u8)
}

fn exit_of(e: &Error) -> Exit {
    match e.code {
        _ if e.message == SAID || e.message == LEFT => Exit::Interrupted,
        Code::InvalidInput => Exit::Usage,
        Code::NoDevice => Exit::NoDevice,
        Code::Unsupported => Exit::Unsupported,
        Code::NeedsInput => Exit::NeedsInput,
        Code::Network => Exit::Network,
        _ => Exit::Failed,
    }
}

pub(super) fn left() -> Error {
    Error::new(Code::Refused, LEFT)
}

/// The device the run is for.
pub(super) struct Unit {
    /// Its own system: "iOS".
    pub os: String,
    /// None until DFU mode says which one it is.
    device: Option<Device>,
    /// The flags, kept to this device's place on USB.
    global: Global,
    found: Option<Found>,
    /// The install system runs on it already.
    installing: bool,
    /// The installer's driver takes it on from where it is: no steps into
    /// DFU mode before it.
    enters: bool,
    /// The board whose steps into download mode come first.
    download: Option<String>,
    /// Its Touch ID calibration is lost with its own system.
    touch_id: bool,
}

impl Unit {
    fn word(&self) -> &'static str {
        self.device.as_ref().map_or_else(orchard_flow::device_word, |device| orchard_flow::model_word(device.model))
    }

    /// TEXT, written for an iPad, for this device: the flow of a new start
    /// doesn't know yet which it is.
    pub(super) fn says(&self, text: &str) -> String {
        match &self.device {
            Some(device) => orchard_flow::for_model(device.model, text),
            None => for_device(text).to_owned(),
        }
    }

    pub(super) fn version(&self) -> Option<OsVersion> {
        self.device.as_ref().map(|device| device.os)
    }

    fn arm(&self) -> bool {
        self.device.as_ref().is_some_and(|device| device.arm)
    }

    /// One of Apple's, whose own system stays beside the new one.
    fn apple(&self) -> bool {
        self.device.as_ref().is_none_or(|device| !device.whole_device && !orchard_flow::replaces_data(device.model))
    }
}

/// Whether the driver takes `device`, found in `mode`, on by itself.
fn enters(device: &Device, mode: Mode, kloader: bool) -> bool {
    device.whole_device || orchard_flow::replaces_data(device.model) || device.routes.needs_pwned() || (device.routes.kdfu && (kloader || mode != Mode::Normal))
}

/// What comes next on the storage.
#[derive(Clone, PartialEq, Eq)]
enum Next {
    /// The install system, and the storage as it is there.
    Install,
    /// Room is made first.
    Room,
    /// The device's own system goes, approved as named.
    Erase(Vec<String>),
}

/// What of the storage was agreed on before the install system read it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Agreed {
    /// Nothing: asked there.
    No,
    /// Beside the device's own system, where that erases nothing.
    Beside,
    /// This place, and what it erases.
    As(Place),
}

impl Agreed {
    /// Whether `place`, as the install system read it, is what was agreed.
    fn holds(&self, place: &Place) -> bool {
        match self {
            Agreed::No => false,
            Agreed::Beside => place.erased().is_empty(),
            Agreed::As(then) => same(&then.erased(), &place.erased()) && then.now.abs_diff(place.now) <= 1 && then.bytes.abs_diff(place.bytes) <= 1_000_000_000,
        }
    }
}

/// The whole run.
fn steps(ui: &Ui, global: &Global, args: &InstallArgs, given: &Given) -> Result<()> {
    if args.demo.is_some() && !cfg!(debug_assertions) {
        return Err(Error::new(Code::Unsupported, "the demo is only in development builds"));
    }
    args.kdfu.apply().map_err(|why| Error::new(Code::InvalidInput, why))?;
    // --split is the consent to resize iOS on the 32-bit boards too.
    orchard_runtime::kloader::set_shrink_allowed(args.split.is_some());
    let mut unit = match args.demo {
        Some(case) => pretend_unit(ui, global, case),
        None => unit(ui, global, args)?,
    };
    if let Some(device) = &unit.device {
        orchard_flow::set_device_model(device.model);
    }
    // For the whole run: the install system is asked about too.
    let _watching = args.demo.is_none().then(|| ui.watch(unit.global.selector(None)));
    let system = system(ui, global, args, given, unit.device.as_ref().map(|d| d.arm))?;
    let start = Start { global: unit.global.clone(), args, given, system };
    ui.now("Reading the release");
    let executor = driver::executor_for(&start.options(None), &start.listed(global)?)?;
    let release = executor.release()?;
    orchard_flow::set_system_name(&release.name);
    if !given.asks_system {
        ui.answered("System", format!("{} {}", release.name, release.version).trim_end());
    }
    if args.demo.is_none() {
        if let Some(device) = &unit.device {
            fits_board(&release, &executor.release_for(&device.board)?, device, given)?;
        }
    }
    // What is large comes in while the person takes the device to DFU mode;
    // the install goes on from there.
    // The kernel first: the start itself waits for it.
    let layer = unit.device.as_ref().filter(|_| args.demo.is_none()).and_then(|device| Some(executor.release_for(&device.board).ok()?.platform_for(&device.board)?.layer.clone()));
    let ahead = Ahead::start(args.demo.is_none().then(|| (executor.clone(), layer.into_iter().chain([release.root.clone()]).collect())));

    let space = Space::of(release.minimum_bytes, release.recommended_bytes);
    let known = || Known {
        user: release.account_user.clone().unwrap_or_else(|| "user".into()),
        password: given.password.clone(),
        wants_pin: release.account_pin,
        pin: given.pin.clone(),
        ssh: if args.ssh { Some(true) } else if args.no_ssh { Some(false) } else { None },
    };
    let mut account: Option<Account> = None;
    let mut first_try = true;
    let mut way = Way::Asked;
    let asks_room = args.split.is_some() || args.access_route().is_some();
    let ours = unit.apple() && !unit.arm() && !unit.installing && args.disk.is_none();
    let (mut next, mut agreed) = match () {
        _ if ours && asks_room => (Next::Room, Agreed::No),
        _ if args.no_split => (Next::Install, Agreed::Beside),
        // The storage is settled before the first way into DFU mode.
        _ if ours && !args.yes => before(ui, &unit, args, (&release.name, space))?,
        _ => (Next::Install, Agreed::No),
    };
    loop {
        if next == Next::Room {
            let (made, restarts) = make_room(ui, &mut unit, &start, (&release.name, space), way)?;
            next = match made {
                Made::Erase(named) => Next::Erase(named),
                _ => Next::Install,
            };
            unit.installing = false;
            // The room was made by this run: nothing is left to ask.
            agreed = if next == Next::Install { Agreed::Beside } else { Agreed::No };
            way = if restarts { Way::Restarting } else { Way::Asked };
        }
        match args.demo {
            _ if unit.installing || unit.enters => {}
            Some(case) => pretend_dfu(ui, &unit, case, way)?,
            None => drop(resize::reach_dfu(&unit.global, args.wait, ui)?),
        }
        ahead.stop();
        let mut round = Round::begin(&start, &space, Goal::Install, unit.version(), args.demo.filter(|case| *case == DemoInstall::Retry && std::mem::take(&mut first_try)).is_some())?;
        round.download = unit.download.clone();
        ui.now(&unit.says("Starting your iPad"));
        // What the person has to do for the start comes before the account.
        round.sets_out(ui)?;
        let mut turn = round.turn();
        if account.is_none() && !matches!(turn, Turn::Writes | Turn::Done) {
            account = Some(ask_account(ui, known(), &mut round, &unit)?);
            ui.now(&unit.says("Starting your iPad"));
            turn = round.wait(ui)?;
        } else if matches!(turn, Turn::Waits) {
            turn = round.wait(ui)?;
        }
        if let Some(device) = round.flow.as_ref().and_then(|flow| flow.state.device()) {
            if args.demo.is_none() && unit.device.as_ref().is_none_or(|known| known.board != device.board) {
                // Named only once it started.
                fits_board(&release, &round.handle.executor.release_for(&device.board)?, device, given)?;
            }
            unit.touch_id |= args.demo.is_none() && Catalog::open(&unit.global.data_dir()?).is_ok_and(|catalog| calibrated(&catalog, device));
            unit.device = Some(Device { os: unit.device.as_ref().map_or(device.os, |known| known.os), ..device.clone() });
            if unit.found.is_none() && args.demo.is_none() {
                unit.os = orchard_flow::model_os(device.model).to_owned();
            }
        }
        let layout = match turn {
            Turn::Waits => unreachable!("waited for"),
            Turn::Failed(why) => {
                if let Some(why) = why {
                    ui.say(&why);
                }
                // Plugged in again meanwhile, it would start behind the
                // question.
                drop(round);
                let hint = if unit.enters { "" } else { "DFU mode once more" };
                let ways = [("Try again".to_owned(), hint.to_owned()), ("Leave".to_owned(), String::new())];
                if ui.choose(&unit.says("Starting your iPad didn't work"), &ways) != Some(0) {
                    return Err(left());
                }
                unit.installing = false;
                way = Way::Buttons;
                continue;
            }
            Turn::Writes | Turn::Done => None,
            Turn::Ready(layout) => Some(layout),
        };
        let mut approved = None;
        if let Some(layout) = layout {
            approved = Some(match placed(ui, &unit, args, &mut round, &layout, (&release.name, space), &agreed, &next)? {
                Some(layout) => layout,
                None => {
                    drop(round);
                    next = Next::Room;
                    way = Way::Buttons;
                    continue;
                }
            });
            round.install(account.as_ref().expect("asked above"));
        }
        return finish(ui, &unit, args, round, &release, account.as_ref(), approved);
    }
}

/// The way for a device whose storage was split by an earlier install.
const SKIP: &str = "Skip this step";

/// Where the system goes, asked before the device leaves its system, so that
/// making room or erasing comes first: on the real storage where a Linux of
/// ours runs and lists it, else by what the person wants. The install system
/// reads the storage again before anything is written.
fn before(ui: &Ui, unit: &Unit, args: &InstallArgs, (name, space): (&str, Space)) -> Result<(Next, Agreed)> {
    let device = unit.device.as_ref();
    let resizable = device.is_none_or(|device| args.demo.is_some() || !resize::route_choices(device).is_empty());
    let erasable = device.is_some_and(orchard_flow::rules::whole_ipad);
    if !resizable && !erasable {
        return Ok((Next::Install, Agreed::No));
    }
    if let Some(layout) = listed(ui, unit, args) {
        if let Some(place) = Place::of(&layout, &unit.os, name).filter(|_| layout.goes_in(&space)) {
            let place = Place { resizable, erasable, ..place };
            loop {
                return Ok(match ui.place(&place) {
                    Placed::Install => (Next::Install, Agreed::As(place)),
                    Placed::Resize => (Next::Room, Agreed::No),
                    Placed::Leave => return Err(left()),
                    Placed::Erase => {
                        let things = all_of(&layout, &unit.os);
                        if !ui.erases_all(&things, &erase_notes(unit)) {
                            continue;
                        }
                        (Next::Erase(things), Agreed::No)
                    }
                });
            }
        }
    }
    let (rows, ways) = wishes(&unit.os, name, resizable, erasable);
    let asks: Vec<usize> = (0..ways.len()).filter(|i| ways[*i] != Placed::Resize).collect();
    loop {
        return Ok(match ways[ui.choose_or_ask("Storage", &rows, &asks).ok_or_else(left)?] {
            Placed::Resize => (Next::Room, Agreed::No),
            Placed::Erase => {
                let things = vec![format!("{}, your apps and data", unit.os)];
                if !ui.erases_all(&things, &erase_notes(unit)) {
                    continue;
                }
                (Next::Erase(things), Agreed::No)
            }
            _ => {
                let why = [
                    format!("{name} can only be installed into storage that has been split off for it. That happens once, during the first install."),
                    for_device("Only skip it if this iPad has been set up before.").to_string(),
                ];
                if !ui.skips(("Storage", SKIP), &why) {
                    continue;
                }
                (Next::Install, Agreed::Beside)
            }
        });
    }
}

/// The ways to a place for the system where the storage can't be read yet.
/// Nothing says then whether it was split before, so none is guessed: a
/// first install makes room, and skipping that is asked once more.
fn wishes(os: &str, name: &str, resizable: bool, erasable: bool) -> (Vec<(String, String)>, Vec<Placed>) {
    let mut ways = Vec::new();
    if resizable {
        ways.push((("Split the storage".to_owned(), format!("{os} gives up space for {name}")), Placed::Resize));
    }
    if erasable {
        ways.push(((format!("Erase {os}"), "everything on it goes".to_owned()), Placed::Erase));
    }
    ways.push(((SKIP.to_owned(), for_device("only if this iPad has been set up before").to_string()), Placed::Install));
    ways.into_iter().unzip()
}

/// The storage as a Linux of ours that runs on the device lists it. Its own
/// system tells nothing of it, so nothing is said to be read there.
fn listed(ui: &Ui, unit: &Unit, args: &InstallArgs) -> Option<Layout> {
    const READING: &str = "Reading the storage";
    if let Some(case) = args.demo {
        if case != DemoInstall::Existing {
            return None;
        }
        ui.now(READING);
        std::thread::sleep(Duration::from_secs(1));
        return orchard_runtime::demo::storage();
    }
    let usb = &unit.found.as_ref().filter(|found| found.usb.mode == Mode::Linux && found.usb.system == Some(System::Installed))?.usb;
    ui.now(READING);
    let store = orchard_cache::store::Store::open(unit.global.cache.as_deref()).ok()?;
    let one = orchard_device::select::Selector { location: Some(usb.location.clone()), ..Default::default() };
    orchard_runtime::storage_now::of_linux(store.dir(), &one).inspect_err(|e| orchard_cache::note!("the storage as it runs: {e}")).ok()
}

/// Where the system goes on the storage the install system read, and the
/// approval of what that erases: the storage as approved. None: room is made
/// first.
#[allow(clippy::too_many_arguments)]
fn placed(ui: &Ui, unit: &Unit, args: &InstallArgs, round: &mut Round, layout: &Layout, (name, space): (&str, Space), agreed: &Agreed, next: &Next) -> Result<Option<Layout>> {
    // A disk file, or an empty one: the plan is on the device from an
    // earlier run.
    if args.disk.is_some() || layout.total_gb == 0 {
        return Ok(Some(layout.clone()));
    }
    if !unit.apple() {
        let device = unit.device.as_ref().expect("known by now");
        let (things, note) = match device.whole_device {
            true => (vec![format!("{} ({} GB)", unit.os, layout.total_gb)], orchard_flow::whole_device_body(device, name)),
            false => (layout.outside.iter().map(|p| format!("{} ({} GB)", p.name, p.gb)).collect(), orchard_flow::erases_text().to_owned()),
        };
        return match args.yes || ui.erases_all(&things, &[note]) {
            true => {
                if args.yes {
                    ui.answered("Erases", &things.join(", "));
                }
                Ok(Some(layout.clone()))
            }
            false => Err(leave(ui, unit)),
        };
    }
    let resizable = !unit.arm() && !args.no_split;
    let erasable = !args.no_split && round.flow.as_ref().is_some_and(Flow::whole_ipad_from_here);
    let place = Place::of(layout, &unit.os, name).filter(|_| layout.goes_in(&space)).map(|place| Place { resizable, erasable, ..place });
    if let Next::Erase(named) = next {
        let all = all_of(layout, &unit.os);
        if erasable && same(named, &all) {
            return erased(ui, unit, round, (name, space)).map(Some);
        }
        // Gone already, from a run before this one.
        if layout.ipados_gb > 0 {
            ui.warn("The storage isn't as it was when you approved it. Nothing was erased yet.");
        }
    }
    if let (Agreed::As(_), Some(place)) = (agreed, &place) {
        if !agreed.holds(place) {
            ui.warn("The storage isn't as it was read before. Nothing was erased yet.");
        }
    }
    loop {
        let placed = match &place {
            Some(place) if args.yes || agreed.holds(place) => {
                // Said already where it was agreed on.
                if args.yes || *agreed == Agreed::Beside {
                    ui.answered("Storage", &place.answer());
                }
                Placed::Install
            }
            Some(place) => ui.place(place),
            None if !resizable && !erasable => {
                let (title, body) = orchard_flow::no_room_text(Some(layout), &space, name, unit.arm());
                return Err(Error::new(Code::Refused, title).hint(for_device(&body)));
            }
            None => no_room(ui, unit, name, space.minimum_gb(), resizable, erasable),
        };
        match placed {
            Placed::Install => return Ok(Some(layout.clone())),
            Placed::Resize => return Ok(None),
            Placed::Leave => return Err(leave(ui, unit)),
            // Not approved: back to the storage.
            Placed::Erase if !ui.erases_all(&all_of(layout, &unit.os), &erase_notes(unit)) => {}
            Placed::Erase => return erased(ui, unit, round, (name, space)).map(Some),
        }
    }
}

/// Erases the device's own system, approved before, and says where the new
/// one goes then.
fn erased(ui: &Ui, unit: &Unit, round: &mut Round, (name, space): (&str, Space)) -> Result<Layout> {
    ui.now("Reading the storage");
    let whole = round.erase(ui)?;
    let Some(place) = Place::of(&whole, &unit.os, name) else {
        return Err(Error::new(Code::Unsupported, format!("{name} needs {} GB, and this storage has {} GB", space.minimum_gb(), whole.total_gb)));
    };
    ui.answered("Storage", &place.answer());
    Ok(whole)
}

/// Whether `now` is what was approved as `named`: the same things, each
/// within a GB of its size, or approved without one.
fn same(named: &[String], now: &[String]) -> bool {
    let read = |thing: &str| {
        let size = thing.rsplit_once(" (").and_then(|(name, rest)| Some((name.to_owned(), rest.split(' ').next()?.parse::<u32>().ok()?)));
        size.map_or_else(|| (thing.split(',').next().unwrap_or(thing).to_owned(), None), |(name, gb)| (name, Some(gb)))
    };
    named.len() == now.len()
        && named.iter().zip(now).all(|(a, b)| {
            let (a, b) = (read(a), read(b));
            a.0 == b.0 && a.1.zip(b.1).is_none_or(|(a, b)| a.abs_diff(b) <= 1)
        })
}

/// No place beside the device's own system: what can be done about it.
fn no_room(ui: &Ui, unit: &Unit, name: &str, needs: u32, resizable: bool, erasable: bool) -> Placed {
    let title = format!("{name} needs {needs} GB beside {}", unit.os);
    let mut ways = Vec::new();
    if resizable {
        ways.push((format!("Resize {}, your apps and data stay", unit.os), Placed::Resize));
    }
    if erasable {
        ways.push((format!("Erase {}", unit.os), Placed::Erase));
    }
    ways.push(("Leave".to_owned(), Placed::Leave));
    let names: Vec<&str> = ways.iter().map(|(way, _)| way.as_str()).collect();
    let placed = ui.offer(&title, &names).map_or(Placed::Leave, |i| ways[i].1);
    // Erasing has its own question, which can lead back here.
    if placed == Placed::Resize {
        ui.answered(&title, &format!("Resize {}", unit.os));
    }
    placed
}

/// What to know before the device's own system is erased.
fn erase_notes(unit: &Unit) -> Vec<String> {
    let (os, word) = (&unit.os, unit.word());
    let mut notes = vec![
        format!("**Back up your {word} first.** To get {os} back, restore it with Finder or Apple Devices."),
        format!("From then on your {word} only starts with a computer: orchard launch."),
    ];
    if unit.touch_id {
        notes.push(format!("Touch ID in Linux needs this {word}'s **FSCl.bin**. Save it from {os} first: only restoring {os} brings it back."));
    }
    notes
}

/// Whether Touch ID's own calibration goes with iOS (orchard
/// docs/remove-ios.md): A8 to A10, on a model with a home button.
fn has_calibration(chip: &str, model: orchard_flow::Model) -> bool {
    let chip = chip.trim_end_matches(|c: char| c.is_ascii_uppercase());
    matches!(chip, "A8" | "A9" | "A10") && matches!(model, orchard_flow::Model::IpadHome | orchard_flow::Model::IphoneHome)
}

/// The connected device, or the one the person is about to connect.
fn unit(ui: &Ui, global: &Global, args: &InstallArgs) -> Result<Unit> {
    let catalog = Catalog::open(&global.data_dir()?)?;
    // One that waits in m1n1's proxy goes back to its own system first.
    if let Some(usb) = install::running_ours(global).filter(|usb| usb.mode == Mode::M1n1) {
        ui.now("Restarting it");
        orchard_runtime::launcher::restart_at(&usb);
        install::wait_gone(&usb.location, Mode::M1n1, Duration::from_secs(15));
    }
    let sticks = orchard_runtime::download_boards(&catalog);
    let named = global.device.board.as_deref().and_then(|board| catalog.board(board).ok());
    // A board USB shows only in its download mode, named and not there yet.
    if let Some(stick) = named.as_ref().and_then(|board| sticks.iter().find(|stick| stick.board == board.name)).filter(|_| elsewhere(global).is_none()) {
        return Ok(downloads(ui, global, stick));
    }
    let galaxy = named.as_ref().is_some_and(|board| board.maker == "samsung");
    if galaxy && elsewhere(global).is_none() {
        into_samsung_download(ui, global)?;
    }
    let offered = sticks.first().map(|d| brief(&d.name).to_owned());
    let found = match elsewhere(global) {
        Some(_) => None,
        None => choose_or(global, &catalog, args.wait, ui, Some(offered.as_deref().unwrap_or("another device")))?,
    };
    let Some(found) = found else {
        return match (elsewhere(global), sticks.first()) {
            (Some(usb), _) => not_apples(ui, global, &catalog, args, usb),
            (None, Some(stick)) => Ok(downloads(ui, global, stick)),
            (None, None) => Err(Error::new(Code::NoDevice, "no device is connected").hint("Connect it by USB and run this again.")),
        };
    };
    if let Some(device) = &found.device {
        orchard_flow::set_device_model(device.model);
    }
    let enters = found.device.as_ref().is_some_and(|device| enters(device, found.usb.mode, !args.kdfu.no_kloader));
    let mut only = global.clone();
    only.device = match (enters, found.ios.as_ref().and_then(|ios| ios.ecid.clone()).or_else(|| found.usb.identity.ecid.clone())) {
        // It can come back at another port: known by itself, where it said so.
        (true, Some(ecid)) => DeviceArgs { ecid: Some(ecid), ..Default::default() },
        (true, None) => global.device.clone(),
        (false, _) => DeviceArgs { location: Some(found.usb.location.clone()), ..Default::default() },
    };
    let touch_id = found.device.as_ref().is_some_and(|device| calibrated(&catalog, device));
    Ok(Unit {
        touch_id,
        enters,
        download: None,
        os: resize::system_of(&found),
        device: found.device.clone(),
        global: only,
        installing: found.usb.mode == Mode::Linux && found.usb.system == Some(System::Install),
        found: Some(found),
    })
}

/// The device that is none of Apple's, of those the flags leave.
fn elsewhere(global: &Global) -> Option<orchard_usb::Device> {
    let selector = orchard_device::select::Selector { board: None, ..global.selector(None) };
    orchard_usb::list().unwrap_or_default().into_iter().find(|d| matches!(d.mode, Mode::Brom | Mode::Preloader | Mode::Fastboot | Mode::SamsungDownload) && selector.matches(d))
}

/// A unit whose steps into download mode come first.
fn downloads(ui: &Ui, global: &Global, stick: &Device) -> Unit {
    orchard_flow::set_device_model(stick.model);
    ui.answered("Device", brief(&stick.name));
    Unit { os: orchard_flow::model_os(stick.model).to_owned(), device: Some(stick.clone()), global: global.clone(), found: None, installing: false, enters: true, download: Some(stick.board.clone()), touch_id: false }
}

/// A Fire TV Stick in its boot ROM's download mode, or a Galaxy: one in
/// Samsung's download mode gets its loader first, as approved.
fn not_apples(ui: &Ui, global: &Global, catalog: &Catalog, args: &InstallArgs, usb: orchard_usb::Device) -> Result<Unit> {
    let mut device = None;
    if usb.mode == Mode::SamsungDownload {
        orchard_flow::set_device_model(Model::Galaxy);
        let phone = samsung::download_phone(global)?.ok_or_else(|| Error::new(Code::NoDevice, "the phone left download mode"))?;
        let board = samsung::board_for(catalog, global.device.board.as_deref())?;
        let loader = samsung::loader(catalog, &board)?;
        ui.answered("Device", brief(&board.display_name));
        let (_, body) = samsung::changes(loader, &board);
        if !args.yes && !ui.erases_all(&["Android's kernel".to_owned()], &[body]) {
            return Err(left());
        }
        let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
        let say = |text: &str| ui.say(text);
        ui.now(&format!("Fetching {}", loader.name()));
        let image = samsung::image(global, catalog, &store, &board, None, &say)?;
        ui.now(&format!("Putting {} on the phone, hold Volume Down if it doesn't restart into fastboot", loader.name()));
        samsung::put(loader, &image, &phone, &say)?;
        ui.done(&format!("{} is on the phone", loader.name()));
        device = Some(orchard_runtime::describe(catalog, &board, ""));
    } else if let Some(seen) = orchard_runtime::identify(catalog, &usb) {
        orchard_flow::set_device_model(seen.device.model);
        ui.answered("Device", brief(&seen.device.name));
        device = Some(seen.device).filter(|device| !device.board.is_empty());
    }
    let os = device.as_ref().map_or_else(orchard_flow::device_os, |device| orchard_flow::model_os(device.model)).to_owned();
    Ok(Unit { os, device, global: global.clone(), found: None, installing: false, enters: true, download: None, touch_id: false })
}

/// The steps into Samsung's download mode, until a phone is there.
fn into_samsung_download(ui: &Ui, global: &Global) -> Result<()> {
    const TITLE: &str = "Put your Galaxy in download mode";
    let steps = samsung::steps();
    super::term::forget_typed();
    ui.step(TITLE, |room| numbered(&steps, room));
    while elsewhere(global).is_none() {
        if ui.key(Duration::from_millis(250)) == Key::Leave {
            ui.step_over(TITLE, None);
            return Err(left());
        }
    }
    ui.step_over(TITLE, Some("Ready"));
    Ok(())
}

fn calibrated(catalog: &Catalog, device: &Device) -> bool {
    catalog.board(&device.board).and_then(|board| catalog.board_chip(&board)).is_ok_and(|chip| has_calibration(&chip.name, device.model))
}

/// The release covers this board, and a kernel built here is for it.
fn fits_board(release: &Release, here: &Release, device: &Device, given: &Given) -> Result<()> {
    if let Some((platform, boards)) = given.kernel.as_ref().filter(|(_, boards)| !boards.contains(&device.board)) {
        return Err(Error::new(Code::InvalidInput, format!("the kernel was built for {platform} ({}), and this {} is {}", boards.join(", "), device.name, device.board)).hint(format!("Name the device: --device {}", device.board)));
    }
    match here.platform_for(&device.board) {
        Some(_) => Ok(()),
        None => Err(Error::new(Code::Unsupported, format!("{} isn't available for the {}", release.name, brief(&device.name)))),
    }
}

/// The system: the one named, or the person's choice, and its channel.
fn system(ui: &Ui, global: &Global, args: &InstallArgs, given: &Given, arm: Option<bool>) -> Result<Option<(String, Option<Channel>)>> {
    if given.named.is_none() && !given.asks_system {
        return Ok(None);
    }
    ui.now("Reading the list of systems");
    let list = install::systems(global, &given.options.orchard, args.demo.is_some())
        .filter(|list| !list.is_empty())
        .ok_or_else(|| Error::new(Code::Network, "the list of systems couldn't be read").hint("Check this computer's internet connection and run this again."))?;
    let index = match &given.named {
        Some(id) => list.iter().position(|d| d.system.id == *id).ok_or_else(|| {
            let known: Vec<&str> = list.iter().map(|d| d.system.id.as_str()).collect();
            Error::new(Code::InvalidInput, format!("there is no system {id}")).hint(format!("There are: {}", known.join(", ")))
        })?,
        None => {
            let rows: Vec<(String, String, Option<String>)> =
                list.iter().map(|d| (d.system.name.clone(), String::new(), arm.and_then(|arm| d.system.unavailable.tag(arm)).map(|tag| tag.to_string()))).collect();
            if rows.iter().all(|(.., off)| off.is_some()) {
                return Err(Error::new(Code::Unsupported, "no system is available for this device yet"));
            }
            ui.choose_among("System", &rows).ok_or_else(left)?
        }
    };
    let system = &list[index].system;
    if let Some(why) = install::unavailable_on(system, arm) {
        return Err(Error::new(Code::Unsupported, format!("{} isn't available for this device", system.name)).hint(why));
    }
    let channel = match install::channel_given(args, system)? {
        Some(channel) => channel,
        None if system.channels.len() < 2 => system.pick(None),
        None => {
            let rows: Vec<(String, String)> = system.channels.iter().map(|offer| (offer.title.clone(), offer.description.clone().unwrap_or_default())).collect();
            system.channels[ui.choose("Version", &rows).ok_or_else(left)?].channel
        }
    };
    Ok(Some((system.id.clone(), Some(channel))))
}

/// What every start of the installer's driver in this run begins with.
pub(super) struct Start<'a> {
    global: Global,
    pub args: &'a InstallArgs,
    given: &'a Given,
    system: Option<(String, Option<Channel>)>,
}

impl Start<'_> {
    pub fn options(&self, disk: Option<DiskFile>) -> driver::Options {
        let (args, given) = (self.args, self.given);
        install::driver_options(App::Installer, &self.global, Some(given.index.clone()), self.system.clone(), args.boot_route(), args.busy_cpu, args.m1n1.as_deref(), given.platform.clone(), given.tools.clone(), disk, given.options.clone())
    }

    /// orchard's list, where the system is one of it.
    fn listed(&self, global: &Global) -> Result<Vec<orchard_runtime::distributions::Distribution>> {
        match &self.system {
            None => Ok(Vec::new()),
            Some(_) => install::systems(global, &self.given.options.orchard, self.args.demo.is_some()).ok_or_else(|| Error::new(Code::Network, "the list of systems couldn't be read")),
        }
    }
}

/// The system's own download, running until the install takes it over.
struct Ahead {
    stop: Arc<AtomicBool>,
    thread: std::cell::Cell<Option<std::thread::JoinHandle<()>>>,
}

impl Ahead {
    fn start(what: Option<(orchard_runtime::exec::Executor, Vec<Receipt>)>) -> Ahead {
        let stop = Arc::new(AtomicBool::new(false));
        let over = stop.clone();
        let thread = what.map(|(executor, receipts)| {
            std::thread::spawn(move || {
                for receipt in receipts {
                    if let Err(e) = executor.download_ahead(&receipt, &|| !over.load(Ordering::SeqCst)) {
                        // The install fetches it itself, and says what is wrong then.
                        orchard_cache::note!("the download ahead of the install: {e}");
                    }
                }
            })
        });
        Ahead { stop, thread: thread.into() }
    }

    /// Ends it, with what came kept.
    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The account, answered while the device starts.
fn ask_account(ui: &Ui, known: Known, round: &mut Round, unit: &Unit) -> Result<Account> {
    let mut form = Form::new(known);
    if form.answered() {
        ui.answered("Account", &form.answer());
        return Ok(form.account());
    }
    super::term::forget_typed();
    let mut redraw = true;
    let mut shown = None;
    loop {
        while round.step(None, Duration::ZERO)? {}
        let needs = meanwhile(round, unit);
        if redraw || needs != shown {
            ui.questions(|room| form.rows(room, needs.as_deref()), false);
            (redraw, shown) = (false, needs);
        }
        let key = ui.key(Duration::from_millis(100));
        if key == Key::Nothing {
            continue;
        }
        redraw = true;
        match form.press(key) {
            Some(Ends::Done) => {
                ui.questions(|_| form.over(true), true);
                orchard_cache::runlog::line("shown", &format!("Account: {}", form.answer()));
                return Ok(form.account());
            }
            Some(Ends::Left) if ui.leaves(LEAVE, "Leave") => {
                ui.step_over("Account", None);
                return Err(leave(ui, unit));
            }
            _ => {}
        }
    }
}

/// What the device needs from the person while the account is answered; None
/// while it goes on by itself.
fn meanwhile(round: &Round, unit: &Unit) -> Option<String> {
    let flow = round.flow.as_ref();
    match round.stuck() {
        Some(Stuck::Allow) => return Some("Your Mac asks to connect it: click Allow".into()),
        Some(Stuck::Plug) => return Some(unit.says("Unplug the cable at your iPad and plug it back in")),
        None if flow.is_some_and(|flow| flow.boot_stalled) => return Some(unit.says("Unplug the cable at your iPad and plug it back in")),
        None => {}
    }
    if flow.is_some_and(Flow::refusing) {
        return Some("Unplug the devices you don't want to install on".into());
    }
    // Said, with the way on, once the account is there.
    matches!(round.turn(), Turn::Failed(_)).then(|| unit.says("Starting your iPad didn't work, it is tried again after this"))
}

/// The person leaves with the install system started: how the device gets
/// back to its own.
fn leave(ui: &Ui, unit: &Unit) -> Error {
    let back = unit.device.as_ref().map(|d| orchard_flow::restart_steps(d.sequence)).unwrap_or("restart it");
    ui.end(&format!("Nothing was changed. To get back to {}, {back}", unit.os));
    Error::new(Code::Refused, SAID)
}

/// The way to make room: the one named, else the one chosen among those that
/// fit, as `orchard resize` asks for it. `runs`: the device's own system runs.
fn helper_for(ui: &Ui, unit: &Unit, args: &InstallArgs, device: &Device, runs: bool) -> Result<Helper> {
    let choices = resize::route_choices(device);
    if let Some(helper) = args.access_route().and_then(install::access_helper) {
        if choices.contains(&helper) {
            return Ok(helper);
        }
        let name = resize::route_names(helper).0;
        if helper == Helper::Ramdisk {
            return Err(Error::new(Code::Unsupported, format!("the ramdisk doesn't start on the {}", brief(&device.name))));
        }
        ui.warn(&format!("{name} doesn't work on this {} with its {}, so another way is taken.", unit.word(), unit.os));
    }
    if args.yes {
        // An app is put on a running system only.
        if let Some(first) = choices.iter().find(|helper| runs || !helper.is_app()) {
            return Ok(*first);
        }
    }
    resize::ask_route(ui, device, runs)
}

/// Makes the room, by the ramdisk or by an app on the device; it restarts
/// into its own system after it, or (false) runs it already.
fn make_room(ui: &Ui, unit: &mut Unit, start: &Start, (name, space): (&str, Space), way: Way) -> Result<(Made, bool)> {
    let args = start.args;
    let size = args.split.flatten();
    if let Some(gb) = size.filter(|gb| *gb < space.minimum_gb()) {
        return Err(Error::new(Code::InvalidInput, format!("{name} needs {} GB, not {gb}", space.minimum_gb())).hint("Nothing was changed."));
    }
    // Which one it is, where only DFU mode says it.
    if unit.device.is_none() {
        let usb = resize::reach_dfu(&unit.global, args.wait, ui)?;
        let catalog = Catalog::open(&unit.global.data_dir()?)?;
        let seen = orchard_runtime::identify(&catalog, &usb).filter(|seen| !seen.device.board.is_empty()).ok_or_else(|| Error::new(Code::Unsupported, "the device in DFU mode is no board the data knows"))?;
        orchard_flow::set_device_model(seen.device.model);
        unit.device = Some(seen.device);
    }
    let device = unit.device.clone().expect("known by now");
    // Asked for once more from the install system, it doesn't run any more.
    let runs = way != Way::Buttons
        && match args.demo {
            Some(case) => case != DemoInstall::Existing,
            None => unit.found.as_ref().is_some_and(|found| found.ios.is_some()),
        };
    let helper = helper_for(ui, unit, args, &device, runs)?;
    // Everything on it can go instead, where it starts without its own.
    let whole = orchard_flow::rules::whole_ipad(&device) && !args.no_split;
    let erases = |layout: &Layout| -> Option<Vec<String>> {
        let things = all_of(layout, &unit.os);
        let ways = [format!("Erase {}", unit.os), "Leave".to_owned()];
        let names: Vec<&str> = ways.iter().map(String::as_str).collect();
        loop {
            let title = format!("{name} needs {} GB, more than {} can spare", space.minimum_gb(), unit.os);
            if !whole || ui.offer(&title, &names) != Some(0) {
                return None;
            }
            if ui.erases_all(&things, &erase_notes(unit)) {
                return Some(things);
            }
        }
    };
    if helper != Helper::Ramdisk {
        return by_app(ui, unit, start, helper, (name, space), way, &erases).map(|made| (made, false));
    }
    let wanted = resize::Wanted {
        files: args.ramdisk_files.as_deref(),
        pongo: args.pongo.clone(),
        wait: args.wait,
        timeout: 300,
        size,
        erase_linux: args.yes,
        remove_snapshot: args.remove_snapshot || (args.yes && size.is_some()),
        adds: Some((name, space)),
        erases: Some(&erases),
    };
    let ended = if let Some(case) = args.demo {
        pretend_dfu(ui, unit, case, way)?;
        resize::pretend(ui, &wanted, &unit.os)?
    } else {
        // Its passcode and version as its own system said them; one started
        // from DFU mode by hand has only what that says.
        let first = unit.found.as_ref();
        let usb = first.map(|found| found.usb.clone()).or_else(|| orchard_usb::list().ok()?.into_iter().find(|d| unit.global.selector(None).matches(d)));
        let usb = usb.ok_or_else(|| Error::new(Code::NoDevice, "the device isn't connected"))?;
        let location = usb.location.clone();
        let found = Found { usb, device: Some(device), ios: first.and_then(|found| found.ios.clone()), ramdisk: None };
        let catalog = Catalog::open(&unit.global.data_dir()?)?;
        let ended = resize::ramdisk(&unit.global, &wanted, &catalog, ui, &found)?.ended;
        ui.now(&format!("Restarting into {}", unit.os));
        install::wait_gone(&location, Mode::Normal, Duration::from_secs(30));
        ended
    };
    // Ctrl-C ends the run again.
    resize::end_on_interrupt();
    Ok((match ended {
        resize::Ended::Split(_) => Made::Room,
        resize::Ended::Erase(named) => Made::Erase(named),
    }, true))
}

/// As [`make_room`], by `helper` in the device's own system.
fn by_app(ui: &Ui, unit: &Unit, start: &Start, helper: Helper, (name, space): (&str, Space), mut way: Way, erases: &dyn Fn(&Layout) -> Option<Vec<String>>) -> Result<Made> {
    let args = start.args;
    let device = unit.device.as_ref().expect("known by now");
    if helper == Helper::Palera1n && device.a11 && args.demo.is_none() {
        resize::a11_passcode_question(device.passcode, ui)?;
    }
    let wants = round::Room { name, space, size: args.split.flatten(), yes: args.yes, remove_snapshot: args.remove_snapshot || args.yes };
    loop {
        match args.demo {
            Some(_) if helper.is_app() => std::env::remove_var("ORCHARD_DEMO_MODE"),
            Some(case) => pretend_dfu(ui, unit, case, way)?,
            // Started from its own system, not from DFU mode.
            None if helper.is_app() => {}
            None => drop(resize::reach_dfu(&unit.global, args.wait, ui)?),
        }
        match round::by_app(ui, start, unit, helper, &wants, erases)? {
            Made::Again(why) => {
                way = Way::Buttons;
                if let Some(why) = why {
                    ui.say(&why);
                    let ways = [("Try again".to_owned(), "DFU mode once more".to_owned()), ("Leave".to_owned(), String::new())];
                    if ui.choose(&format!("Starting {} didn't work", unit.os), &ways) != Some(0) {
                        return Err(left());
                    }
                }
            }
            made => return Ok(made),
        }
    }
}

/// The system written, started, and how to get to it. `approved`: the
/// storage as it was when what goes was approved.
fn finish(ui: &Ui, unit: &Unit, args: &InstallArgs, mut round: Round, release: &Release, account: Option<&Account>, approved: Option<Layout>) -> Result<()> {
    let (name, demo) = (&release.name, args.demo.is_some());
    let writing = format!("Installing {name}");
    let mut since: Option<Instant> = None;
    let (mut lost, mut warned, mut confirmed) = (false, false, false);
    resize::guard_interrupt();
    loop {
        match resize::INTERRUPTS.load(Ordering::SeqCst) {
            0 => {}
            1 if !warned => {
                warned = true;
                ui.warn(&format!("Press Ctrl-C again to stop: {name} is then only partly installed"));
            }
            1 => {}
            _ => return Err(Error::new(Code::Refused, format!("{name} is only partly installed")).hint("Run the install again.")),
        }
        let flow = round.flow.clone().ok_or_else(|| Error::new(Code::Io, "the installer stopped"))?;
        let fetching = install::download_said(&flow);
        if let Some((said, asset)) = &fetching {
            ui.percent(said, orchard_runtime::exec::fetch_percent(*asset).into());
        }
        match &flow.state {
            // Said on the storage step already, for this storage and no other.
            State::ConfirmErase { layout, .. } if !confirmed => {
                if approved.as_ref() != Some(layout) {
                    return Err(Error::new(Code::DeviceChanged, "the storage changed after you approved it").hint("Nothing was written. Run the install again."));
                }
                confirmed = true;
                round.send(Event::Approve(true));
                round.send(Event::Continue);
            }
            State::Installing { percent, streamed, step, link, .. } => {
                let gone = matches!(link, Link::Lost);
                if gone && !lost {
                    ui.warn(for_device("The connection to your iPad dropped. Plug the cable back in, it goes on where it was."));
                }
                lost = gone;
                if let Some(percent) = flow.backup {
                    ui.percent(&format!("Backing up the {}", flow.state.device().map_or("device", |d| orchard_flow::whole_word(d.model))), percent.into());
                } else if *streamed {
                    ui.now_at(&format!("Finishing {name}"), step.as_deref().unwrap_or_default());
                } else if fetching.is_none() {
                    since.get_or_insert_with(Instant::now);
                    ui.percent(&writing, (*percent).into());
                }
            }
            State::InstallFailed { .. } => {
                let why = flow.install_problem.clone().unwrap_or_else(|| "the install system stopped".into());
                let failed = Error::new(Code::Io, format!("{name} couldn't be installed: {why}"));
                // An iPhone 5 goes back to its iOS by itself.
                if let Some(phone) = install::returning_iphone(&flow.state) {
                    resize::end_on_interrupt();
                    ui.now("Waiting for it to start iOS");
                    let back = round.back_in_ios(&phone.id, Some(Duration::from_secs(if args.wait == 0 { 300 } else { args.wait })));
                    let now = if back { "It runs iOS again." } else { "It hasn't started iOS yet: hold the Home and power buttons until the Apple logo appears." };
                    return Err(failed.hint(format!("{} {now}", install::PARTLY_WRITTEN)));
                }
                return Err(failed.hint(flow.install_failed_text()));
            }
            State::Starting { .. } => break,
            State::DfuAgain { .. } | State::NotPrepared { .. } => return Err(Error::new(Code::DeviceChanged, for_device("your iPad left the install system")).hint("Run the install again.")),
            _ => {}
        }
        round.step(Some(ui), Duration::from_millis(100))?;
    }
    resize::end_on_interrupt();
    ui.achieved(&match since {
        Some(since) => format!("Installed {name} in {}", spoken(since.elapsed())),
        None => format!("Installed {name}"),
    });
    let model = unit.device.as_ref().map(|device| device.model);
    // Its storage is a file here, served until the system lets it go.
    if let Some(path) = round.flow.as_ref().and_then(|flow| flow.disk_file.clone()) {
        return serve(ui, name, &path);
    }
    // One that starts by itself where it belongs has nothing to wait for.
    if let Some(line) = model.and_then(orchard_flow::after_install) {
        ui.close("", &[], line);
        return Ok(());
    }
    let mut running = String::new();
    // The system says when it is up, where its release has it do so.
    let wait = orchard_runtime::ready::listen();
    if release.ready.is_some() && !wait.is_zero() {
        // Its USB network is a new accessory to macOS.
        ui.now(&format!("Starting {name}{}", if cfg!(target_os = "macos") { " · click Allow if your Mac asks" } else { "" }));
        let started = Instant::now();
        if demo {
            round.send(Event::SshName("ipad".into()));
        }
        let ready = |round: &Round| round.flow.as_ref().is_some_and(|flow| flow.system_ready);
        while !ready(&round) && started.elapsed() < wait {
            if demo && started.elapsed() > Duration::from_secs(3) {
                round.send(Event::SystemReady);
            }
            round.step(None, Duration::from_millis(200))?;
        }
        match ready(&round) {
            true => running = format!("{name} is running."),
            false => ui.warn(&format!("{name} hasn't said yet that it is up. Look at the screen of your {}.", orchard_flow::device_word())),
        }
    }
    let flow = round.flow.as_ref();
    let mut commands = Vec::new();
    if let Some(account) = account.filter(|account| account.ssh) {
        commands.push(("Sign in", orchard_flow::ssh_command(&account.username, flow.and_then(|flow| flow.ssh_name.as_deref()))));
    }
    let own = model.and_then(|model| orchard_flow::starts_by_itself(model, name));
    if own.is_none() {
        commands.push(("After a restart", "orchard launch".to_owned()));
    }
    let erased = flow.is_some_and(|flow| flow.whole_ipad);
    let note = own.unwrap_or_else(|| if erased { for_device(orchard_flow::RESTART_WITHOUT_IPADOS).to_owned() } else { String::new() });
    ui.close(&running, &commands, &note);
    Ok(())
}

/// A system installed into a disk file runs from it: served until it shuts
/// down.
fn serve(ui: &Ui, name: &str, path: &str) -> Result<()> {
    ui.answered("Disk file", path);
    let _awake = orchard_runtime::disk_file::Awake::hold("Serving a running system's disk (orchard install --disk)");
    ui.now(&format!("{name} runs from this computer, keep this open until it shuts down"));
    resize::guard_interrupt();
    let mut warned = false;
    while orchard_runtime::disk_file::serving() {
        match resize::INTERRUPTS.load(Ordering::SeqCst) {
            0 => {}
            1 | 2 if !warned => {
                warned = true;
                ui.warn(&format!("Shut {name} down first. Ctrl-C twice more stops anyway, like pulling the power."));
            }
            1 | 2 => {}
            _ => return Err(Error::new(Code::Refused, format!("{name} lost its disk while it ran"))),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    resize::end_on_interrupt();
    ui.done(&format!("{name} shut down"));
    ui.end("Start it again with orchard launch --disk");
    Ok(())
}

/// How the scripted device gets into DFU mode this time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// As the case has it running.
    Asked,
    Buttons,
    /// It restarts after the resize.
    Restarting,
}

fn pretend_unit(ui: &Ui, global: &Global, case: DemoInstall) -> Unit {
    let set = |name: &str, value: &str| std::env::set_var(name, value);
    match case {
        DemoInstall::Phone32 => {
            set("ORCHARD_DEMO_DEVICE", "n42");
            // =password stays: iOS wants its root password first.
            if std::env::var_os("ORCHARD_DEMO_KDFU").is_none() {
                set("ORCHARD_DEMO_KDFU", "1");
            }
        }
        DemoInstall::Firetv => set("ORCHARD_DEMO_DEVICE", "firetv"),
        DemoInstall::Lost => set("ORCHARD_DEMO_LOST", "1"),
        _ => {}
    }
    let mut device = orchard_runtime::demo::device();
    if !device.arm {
        device.os = OsVersion::Exact(Version(16, 5, 0));
        // As the data has it for this iPad; the app's demo goes without.
        device.routes.access.push(orchard_flow::Access { named: true, helper: Helper::Ramdisk, versions: vec![(Version(12, 0, 0), None)] });
    }
    orchard_flow::set_device_model(device.model);
    let name = brief(&device.name).to_owned();
    let os = orchard_flow::model_os(device.model).to_owned();
    let version = if device.arm { "10.3.4" } else { "16.5" };
    let stick = device.whole_device;
    ui.now(&if stick { "Connect your iPhone or iPad by USB (f: Fire TV Stick)".to_owned() } else { "Connect your iPhone or iPad by USB".to_owned() });
    std::thread::sleep(Duration::from_millis(900));
    let runs = if case == DemoInstall::Existing { "Debian".to_owned() } else { format!("{os} {version}") };
    ui.answered("Device", &if stick { name } else { format!("{name} · {runs}") });
    set(
        "ORCHARD_DEMO_ENV",
        match case {
            DemoInstall::Fresh | DemoInstall::Retry | DemoInstall::Lost | DemoInstall::Phone32 | DemoInstall::Firetv => "fresh",
            DemoInstall::Existing => "existing",
            DemoInstall::Several => "several",
            DemoInstall::Shrink | DemoInstall::Erase => "full",
        },
    );
    Unit { os, touch_id: !device.arm, installing: false, enters: enters(&device, Mode::Normal, true), download: stick.then(|| device.board.clone()), device: Some(device), global: global.clone(), found: None }
}

fn pretend_dfu(ui: &Ui, unit: &Unit, case: DemoInstall, way: Way) -> Result<()> {
    let device = unit.device.as_ref().expect("the demo's");
    std::env::remove_var("ORCHARD_DEMO_MODE");
    std::env::remove_var("ORCHARD_DEMO_RECOVERY");
    match way {
        Way::Asked => dfu_steps::pretend_way(ui, &unit.global, device, if case == DemoInstall::Existing { DemoDfu::Linux } else { DemoDfu::Ios })?,
        Way::Buttons => dfu_steps::pretend_buttons(ui, &unit.global, device)?,
        Way::Restarting => dfu_steps::pretend_restarted(ui, &unit.global)?,
    }
    // The install finds it there.
    std::env::set_var("ORCHARD_DEMO_MODE", "dfu");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(board: &str) -> Device {
        Device { board: board.into(), ..orchard_runtime::demo::device() }
    }

    #[test]
    fn the_driver_takes_on_what_needs_no_buttons() {
        use orchard_flow::Start::{Ibss, Palera1n};
        let mut tablet = device("j71b");
        tablet.routes.boot = vec![Ibss, Palera1n];
        assert!(!enters(&tablet, Mode::Normal, true));
        // An iPhone 5 goes to kDFU from its own iOS, unless that is off.
        let mut phone = device("n42");
        (phone.arm, phone.routes.kdfu, phone.routes.boot) = (true, true, vec![Ibss]);
        assert!(enters(&phone, Mode::Normal, true) && enters(&phone, Mode::Dfu, false));
        // The person's usbliter8 board takes an A12.
        let mut newer = device("j171");
        newer.routes.boot = vec![Ibss];
        assert!(enters(&newer, Mode::Normal, true));
        let stick = Device { whole_device: true, model: Model::FireTvStick, ..device("tank") };
        let galaxy = Device { model: Model::Galaxy, ..device("a3") };
        assert!(enters(&stick, Mode::Brom, true) && enters(&galaxy, Mode::Fastboot, true));
    }

    #[test]
    fn a_place_agreed_on_before_is_asked_again_once_it_differs() {
        let then = Place { now: 32, bytes: 31_000_000_000, others: vec![("Debian".into(), 31, true)], ..Default::default() };
        let agreed = Agreed::As(then.clone());
        assert!(agreed.holds(&then) && agreed.holds(&Place { now: 33, bytes: 30_500_000_000, ..then.clone() }));
        assert!(!agreed.holds(&Place { others: vec![("Fedora".into(), 31, true)], ..then.clone() }));
        assert!(!agreed.holds(&Place { bytes: 20_000_000_000, ..then.clone() }) && !agreed.holds(&Place { now: 40, ..then.clone() }));
        // Beside means that nothing goes.
        assert!(!Agreed::Beside.holds(&then) && !Agreed::No.holds(&then));
        assert!(Agreed::Beside.holds(&Place { others: vec![("Debian".into(), 31, false)], ..then }));
    }

    #[test]
    fn making_room_comes_first_and_skipping_it_last() {
        let order = |resizable, erasable| wishes("iOS", "Debian", resizable, erasable).1;
        assert_eq!(order(true, true), [Placed::Resize, Placed::Erase, Placed::Install]);
        // What doesn't work isn't offered.
        assert_eq!(order(true, false), [Placed::Resize, Placed::Install]);
        assert_eq!(order(false, true), [Placed::Erase, Placed::Install]);
    }

    #[test]
    fn an_approval_holds_for_the_same_things_only() {
        let list = |things: &[&str]| things.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        let read = list(&["iOS (60 GB), your apps and data", "Debian (31 GB)"]);
        assert!(same(&read, &read));
        assert!(same(&list(&["iOS (61 GB), your apps and data", "Debian (31 GB)"]), &read));
        assert!(!same(&list(&["iOS (64 GB), your apps and data", "Debian (31 GB)"]), &read));
        // Approved before anything read it: only iOS itself was named.
        assert!(same(&list(&["iOS, your apps and data"]), &read[..1]));
        assert!(!same(&list(&["iOS, your apps and data"]), &read));
        assert!(!same(&list(&["iOS (60 GB), your apps and data", "Fedora (31 GB)"]), &read));
    }

    #[test]
    fn calibration_is_kept_in_mind_where_a_device_has_one() {
        use orchard_flow::Model;
        for chip in ["A8", "A8X", "A9", "A9X", "A10", "A10X"] {
            assert!(has_calibration(chip, Model::IpadHome) && has_calibration(chip, Model::IphoneHome), "{chip}");
        }
        // No Touch ID on these models, and another kind of sensor data elsewhere.
        assert!(!has_calibration("A8", Model::Ipod) && !has_calibration("A8", Model::AppleTvRemote));
        assert!(!has_calibration("A7", Model::IphoneHome) && !has_calibration("A11", Model::IphoneHome) && !has_calibration("A12", Model::IphoneNoHome));
    }

    #[test]
    fn how_a_run_ends_says_why() {
        assert!(matches!(exit_of(&left()), Exit::Interrupted));
        assert!(matches!(exit_of(&Error::new(Code::Network, "x")), Exit::Network));
        assert!(matches!(exit_of(&Error::new(Code::Io, "x")), Exit::Failed));
    }
}
