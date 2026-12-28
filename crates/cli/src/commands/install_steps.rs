//! `orchard install` for a person at the terminal, step by step in the look
//! of `orchard resize` and on its parts: the device, the system, DFU mode,
//! the account while the device starts, the storage, and the install. A
//! script, --json and what these steps don't cover go through
//! [`super::install::install`]'s own loop.
use super::account_step::{Ends, Form, Known};
use super::device_step::{brief, choose_or, Found};
use super::install::{self, Exit, InstallArgs};
use super::prompts::{spoken, Key, Placed, Ui, LEFT};
use super::storage::{all_of, Place};
use super::{dfu_steps, resize};
use crate::args::{DemoDfu, DemoInstall, DeviceArgs, Global};
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_flow::{for_device, Account, App, Channel, Device, Event, Flow, Layout, Link, Options, Space, State, UsbMode};
use orchard_runtime::driver::{self, Running};
use orchard_runtime::release::{Platform, Receipt, Release};
use orchard_usb::{Mode, System};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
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

pub enum Outcome {
    Ended(ExitCode),
    /// These steps are not for this device: the installer's own loop goes on,
    /// with the steps into download mode where they were asked for.
    Elsewhere { download: bool },
}

/// Whether these steps cover what the command line asks for.
pub fn takes(args: &InstallArgs) -> bool {
    args.disk.is_none() && args.split.is_none() && !args.yes && !args.remove_snapshot && args.access_route().is_none() && args.ios.is_none() && args.apple_id.is_none() && !args.kdfu.given()
}

pub fn run(global: &Global, args: &InstallArgs, given: &Given) -> Outcome {
    let ui = Ui::logged("orchard install", false, args.log.as_deref());
    resize::end_on_interrupt();
    let ended = steps(&ui, global, args, given);
    match ended {
        Ok(None) => Outcome::Ended(ExitCode::SUCCESS),
        Ok(Some(download)) => Outcome::Elsewhere { download },
        Err(e) => {
            if e.message != SAID {
                ui.failed(&e);
            }
            Outcome::Ended(ExitCode::from(exit_of(&e) as u8))
        }
    }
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

fn left() -> Error {
    Error::new(Code::Refused, LEFT)
}

/// The device the run is for.
struct Unit {
    /// Its own system: "iOS".
    os: String,
    /// None until DFU mode says which one it is.
    device: Option<Device>,
    /// The flags, kept to this device's place on USB.
    global: Global,
    found: Option<Found>,
    /// The install system runs on it already.
    installing: bool,
    /// Its Touch ID calibration is lost with its own system.
    touch_id: bool,
}

impl Unit {
    fn word(&self) -> &'static str {
        self.device.as_ref().map_or_else(orchard_flow::device_word, |device| orchard_flow::model_word(device.model))
    }

    /// TEXT, written for an iPad, for this device: the flow of a new start
    /// doesn't know yet which it is.
    fn says(&self, text: &str) -> String {
        match &self.device {
            Some(device) => orchard_flow::for_model(device.model, text),
            None => for_device(text).to_owned(),
        }
    }
}

/// The whole run. Some: not for this device (whether download mode was
/// asked for).
fn steps(ui: &Ui, global: &Global, args: &InstallArgs, given: &Given) -> Result<Option<bool>> {
    if args.demo.is_some() && !cfg!(debug_assertions) {
        return Err(Error::new(Code::Unsupported, "the demo is only in development builds"));
    }
    let mut unit = match args.demo {
        Some(case) => pretend_unit(ui, global, case),
        None => match unit(ui, global, args.wait)? {
            Ok(unit) => unit,
            Err(download) => return Ok(Some(download)),
        },
    };
    if let Some(device) = &unit.device {
        orchard_flow::set_device_model(device.model);
    }
    let system = system(ui, global, args, given, unit.device.as_ref().map(|d| d.arm))?;
    let start = Start { global: unit.global.clone(), args, given, system };
    ui.now("Reading the release");
    let executor = driver::executor_for(&start.options(), &start.listed(global)?)?;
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
    let ahead = Ahead::start(args.demo.is_none().then(|| (executor.clone(), release.root.clone())));

    let space = Space::of(release.minimum_bytes, release.recommended_bytes);
    let mut account: Option<(Account, String)> = None;
    // The room was made by this run: nothing is left to ask.
    let mut made_room = false;
    let mut first_try = true;
    let mut way = Way::Asked;
    loop {
        match args.demo {
            Some(case) => pretend_dfu(ui, &unit, case, way)?,
            None if unit.installing => {}
            None => drop(resize::reach_dfu(&unit.global, args.wait, ui)?),
        }
        ahead.stop();
        let mut round = Round::begin(&start, &space, args.demo.filter(|case| *case == DemoInstall::Retry && std::mem::take(&mut first_try)).is_some())?;
        ui.now(&unit.says("Starting your iPad"));
        // An install system that runs already may be past the account.
        let mut turn = if unit.installing { round.wait(ui)? } else { Turn::Waits };
        if account.is_none() && !matches!(turn, Turn::Writes | Turn::Done) {
            let known = Known {
                user: release.account_user.clone().unwrap_or_else(|| "user".into()),
                password: given.password.clone(),
                wants_pin: release.account_pin,
                pin: given.pin.clone(),
                ssh: if args.ssh { Some(true) } else if args.no_ssh { Some(false) } else { None },
            };
            account = Some(ask_account(ui, known, &mut round, &unit)?);
            ui.now(&unit.says("Starting your iPad"));
        }
        if matches!(turn, Turn::Waits) {
            turn = round.wait(ui)?;
        }
        if let Some(device) = round.flow.as_ref().and_then(|flow| flow.state.device()) {
            // Named only in DFU mode, or a board other steps are for.
            if device.arm || device.whole_device {
                return Ok(Some(false));
            }
            if args.demo.is_none() && unit.device.is_none() {
                fits_board(&release, &round.handle.executor.release_for(&device.board)?, device, given)?;
            }
            unit.touch_id |= Catalog::open(&unit.global.data_dir()?).is_ok_and(|catalog| calibrated(&catalog, device));
            unit.device = Some(Device { os: unit.device.as_ref().map_or(device.os, |known| known.os), ..device.clone() });
        }
        let layout = match turn {
            Turn::Waits => unreachable!("waited for"),
            Turn::Failed(why) => {
                if let Some(why) = why {
                    ui.say(&why);
                }
                let ways = [("Try again".to_owned(), "DFU mode once more".to_owned()), ("Leave".to_owned(), String::new())];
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
        if let Some(layout) = layout {
            // An empty one: the plan is on the device from an earlier run.
            let planned = layout.total_gb == 0;
            let erasable = round.flow.as_ref().is_some_and(Flow::whole_ipad_from_here);
            let place = Place::of(&layout, &unit.os, &release.name).filter(|_| layout.goes_in(&space)).map(|place| Place { erasable, ..place });
            let resize = loop {
                let placed = match &place {
                    _ if planned => Placed::Install,
                    Some(place) if made_room && place.erased().is_empty() => {
                        ui.answered("Storage", &place.answer());
                        Placed::Install
                    }
                    Some(place) => ui.place(place),
                    None => no_room(ui, &unit, &release.name, space.minimum_gb(), erasable),
                };
                match placed {
                    Placed::Install => break false,
                    Placed::Resize => break true,
                    Placed::Leave => return Err(leave(ui, &unit)),
                    // Not approved: back to the storage.
                    Placed::Erase if !ui.erases_all(&all_of(&layout, &unit.os), &erase_notes(&unit)) => {}
                    Placed::Erase => {
                        ui.now("Reading the storage");
                        let whole = round.erase(ui)?;
                        let Some(place) = Place::of(&whole, &unit.os, &release.name) else {
                            return Err(Error::new(Code::Unsupported, format!("{} needs {} GB, and this storage has {} GB", release.name, space.minimum_gb(), whole.total_gb)));
                        };
                        ui.answered("Storage", &place.answer());
                        break false;
                    }
                }
            };
            if resize {
                drop(round);
                make_room(ui, &unit, args, (&release.name, space))?;
                unit.installing = false;
                (made_room, way) = (true, Way::Restarting);
                continue;
            }
            let (account, _) = account.as_ref().expect("asked above");
            round.install(account);
        }
        return finish(ui, round, &release, account.as_ref().map(|(account, _)| account), args.demo.is_some()).map(|()| None);
    }
}

/// No place beside the device's own system: what can be done about it.
fn no_room(ui: &Ui, unit: &Unit, name: &str, needs: u32, erasable: bool) -> Placed {
    let title = format!("{name} needs {needs} GB beside {}", unit.os);
    let mut ways = vec![(format!("Resize {}, your apps and data stay", unit.os), Placed::Resize)];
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
        format!("From then on your {word} starts with a computer: orchard launch."),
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

/// The connected device; Err: one these steps are not for, and whether the
/// steps into download mode were asked for.
fn unit(ui: &Ui, global: &Global, wait: u64) -> Result<std::result::Result<Unit, bool>> {
    let catalog = Catalog::open(&global.data_dir()?)?;
    // One that waits in m1n1's proxy goes back to its own system first.
    if let Some(usb) = install::running_ours(global).filter(|usb| usb.mode == Mode::M1n1) {
        ui.now("Restarting it");
        orchard_runtime::launcher::restart_at(&usb);
        install::wait_gone(&usb.location, Mode::M1n1, Duration::from_secs(15));
    }
    let stick = orchard_runtime::download_boards(&catalog).first().map(|d| brief(&d.name).to_owned());
    let Some(found) = choose_or(global, &catalog, wait, ui, Some(stick.as_deref().unwrap_or("another device")))? else {
        return Ok(Err(stick.is_some() && !orchard_usb::list().unwrap_or_default().iter().any(|d| !orchard_usb::apple_device(d))));
    };
    if found.device.as_ref().is_some_and(|d| d.arm || d.whole_device || d.routes.kdfu) {
        return Ok(Err(false));
    }
    if let Some(device) = &found.device {
        orchard_flow::set_device_model(device.model);
    }
    let mut only = global.clone();
    only.device = DeviceArgs { location: Some(found.usb.location.clone()), ..Default::default() };
    let touch_id = found.device.as_ref().is_some_and(|device| calibrated(&catalog, device));
    Ok(Ok(Unit {
        touch_id,
        os: resize::system_of(&found),
        device: found.device.clone(),
        global: only,
        installing: found.usb.mode == Mode::Linux && found.usb.system == Some(System::Install),
        found: Some(found),
    }))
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
    let channel = match args.channel.as_deref().and_then(Channel::parse) {
        Some(channel) => channel,
        None if system.channels.len() < 2 => system.pick(None),
        None => {
            let rows: Vec<(String, String)> =
                system.channels.iter().map(|offer| (offer.channel.label().to_string(), if offer.channel.is_newest() { "its newest build" } else { "its latest release" }.to_owned())).collect();
            system.channels[ui.choose("Version", &rows).ok_or_else(left)?].channel
        }
    };
    Ok(Some((system.id.clone(), Some(channel))))
}

/// What every start of the installer's driver in this run begins with.
struct Start<'a> {
    global: Global,
    args: &'a InstallArgs,
    given: &'a Given,
    system: Option<(String, Option<Channel>)>,
}

impl Start<'_> {
    fn options(&self) -> driver::Options {
        let (args, given) = (self.args, self.given);
        install::driver_options(App::Installer, &self.global, Some(given.index.clone()), self.system.clone(), args.boot_route(), args.busy_cpu, args.m1n1.as_deref(), given.platform.clone(), given.tools.clone(), None, given.options.clone())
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
    fn start(what: Option<(orchard_runtime::exec::Executor, Receipt)>) -> Ahead {
        let stop = Arc::new(AtomicBool::new(false));
        let over = stop.clone();
        let thread = what.map(|(executor, receipt)| {
            std::thread::spawn(move || {
                if let Err(e) = executor.download_ahead(&receipt, &|| !over.load(Ordering::SeqCst)) {
                    // The install fetches it itself, and says what is wrong then.
                    orchard_cache::note!("the download ahead of the install: {e}");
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

/// How far a start got.
enum Turn {
    Waits,
    /// The install system runs and read this storage.
    Ready(Layout),
    /// It writes, or finishes, an install begun before.
    Writes,
    Done,
    /// The start didn't work, and why.
    Failed(Option<String>),
}

/// The installer's driver from DFU mode to the installed system.
struct Round {
    handle: Running,
    flows: Receiver<Flow>,
    flow: Option<Flow>,
    /// The mode a Found was answered for: once each.
    answered: Option<UsbMode>,
    said_access: bool,
    others: usize,
    stalled: bool,
    /// The demo's start that doesn't work.
    fails: bool,
    since: Instant,
}

impl Round {
    fn begin(start: &Start, space: &Space, fails: bool) -> Result<Round> {
        let demo = start.args.demo.is_some();
        let (handle, flows) = install::start_with(start.options(), demo).map_err(|e| Error::new(Code::Io, format!("the installer couldn't start: {e}")))?;
        let handle = Running(handle);
        let _ = handle.events.send(Event::Space(*space));
        let args = start.args;
        if let Some(options) = install::flow_options(None, args.boot_route(), &args.tool, args.orchard.as_ref(), args.busy_cpu, true).map_err(|why| Error::new(Code::Unsupported, why))? {
            let _ = handle.events.send(Event::SetOptions(options));
        }
        Ok(Round { handle, flows, flow: None, answered: None, said_access: false, others: 0, stalled: false, fails, since: Instant::now() })
    }

    fn send(&self, event: Event) {
        let _ = self.handle.events.send(event);
    }

    /// The next change within `wait`; false: none came.
    fn step(&mut self, ui: Option<&Ui>, wait: Duration) -> Result<bool> {
        let flow = match self.flows.recv_timeout(wait) {
            Ok(flow) => flow,
            Err(RecvTimeoutError::Timeout) => return Ok(false),
            Err(RecvTimeoutError::Disconnected) => return Err(Error::new(Code::Io, "the installer stopped")),
        };
        if let Some((said, why, exit, _)) = install::failed_asset(&flow) {
            let code = if matches!(exit, Exit::Network) { Code::Network } else { Code::Io };
            return Err(Error::new(code, said).hint(why));
        }
        if let Some(refusal) = &flow.lock_refused {
            let (said, hint) = refusal.split_once('\n').unwrap_or((refusal, ""));
            let error = Error::new(Code::Locked, said);
            return Err(if hint.is_empty() { error } else { error.hint(hint) });
        }
        match &flow.state {
            State::Unsupported { device, not_for } => {
                return Err(match not_for {
                    Some(not_for) => Error::new(Code::Unsupported, format!("{} isn't available for the {}", not_for.system, brief(&device.name))).hint(not_for.why.clone()),
                    None => Error::new(Code::Unsupported, format!("{} isn't supported yet", brief(&device.name))),
                });
            }
            State::UsbAccessNeeded if !self.said_access => {
                if let Some(ui) = ui {
                    self.said_access = true;
                    ui.warn("This computer needs to allow USB access for the device. Approving it asks for your password.");
                    self.send(Event::Continue);
                }
            }
            State::Found { mode, .. } if !flow.refusing() && self.answered != Some(*mode) => {
                self.answered = Some(*mode);
                match mode {
                    // The install's worker opens it by itself.
                    UsbMode::Install => {}
                    UsbMode::PwnedDfu | UsbMode::M1n1 => self.send(Event::Continue),
                    _ => {
                        self.send(Event::Skip);
                        self.send(Event::ConfirmSkip);
                    }
                }
            }
            _ => {}
        }
        // The tool that starts it takes any device: only one may be there.
        let others = if flow.refusing() { flow.others.len() } else { 0 };
        if let Some(ui) = ui.filter(|_| others != self.others) {
            if others > 0 {
                let names: Vec<String> = flow.others.iter().map(|other| format!("{} · {}", other.name, other.mode)).collect();
                ui.warn(&format!("{}\n{}", orchard_flow::SEVERAL_TITLE, names.join("\n")));
                ui.now("Unplug the ones you don't want to install on");
            } else {
                ui.now(for_device("Starting your iPad"));
            }
            self.others = others;
        }
        if let Some(ui) = ui.filter(|_| flow.boot_stalled != self.stalled) {
            self.stalled = flow.boot_stalled;
            if self.stalled {
                ui.warn(for_device("Unplug the cable at your iPad and plug it back in."));
            }
        }
        self.flow = Some(flow);
        Ok(true)
    }

    fn turn(&self) -> Turn {
        let Some(flow) = &self.flow else { return Turn::Waits };
        if self.fails && self.since.elapsed() > Duration::from_secs(3) {
            return Turn::Failed(None);
        }
        match &flow.state {
            State::CreateAccount { env: Some(layout), .. } | State::ConfirmErase { layout, .. } | State::NotPrepared { env: Some(layout), .. } => Turn::Ready(layout.clone()),
            State::Installing { .. } => Turn::Writes,
            State::Starting { .. } => Turn::Done,
            State::DfuAgain { .. } => Turn::Failed(flow.start_problem.clone()),
            State::NotPrepared { .. } => Turn::Failed(None),
            State::InstallFailed { .. } => Turn::Writes,
            _ => Turn::Waits,
        }
    }

    /// Until the start got somewhere.
    fn wait(&mut self, ui: &Ui) -> Result<Turn> {
        let mut told = false;
        loop {
            match self.turn() {
                Turn::Waits => {}
                turn => return Ok(turn),
            }
            self.step(Some(ui), Duration::from_millis(100))?;
            // macOS holds a new accessory back without a word here.
            if cfg!(target_os = "macos") && !told && self.since.elapsed() > Duration::from_secs(45) {
                told = true;
                ui.warn("If your Mac asks to allow an accessory, click **Allow**.");
            }
        }
    }

    /// The device's own system goes too, as approved: the disk as the
    /// install system then reads it.
    fn erase(&mut self, ui: &Ui) -> Result<Layout> {
        for event in [Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad] {
            self.send(event);
        }
        let asked = Instant::now();
        while !self.flow.as_ref().is_some_and(|flow| flow.whole_ipad) {
            if asked.elapsed() > Duration::from_secs(10) {
                return Err(Error::new(Code::Timeout, "the install system didn't take the whole storage").hint("Nothing was changed. Run the install again."));
            }
            self.step(Some(ui), Duration::from_millis(100))?;
        }
        match self.wait(ui)? {
            Turn::Ready(layout) if layout.ipados_gb == 0 => Ok(layout),
            _ => {
                let flow = self.flow.as_ref();
                let why = flow.and_then(|flow| flow.install_problem.clone().or(flow.start_problem.clone())).unwrap_or_else(|| "the install system stopped".into());
                Err(Error::new(Code::Io, why).hint("Nothing was changed. Run the install again."))
            }
        }
    }

    /// The storage and what goes were approved: writes the system.
    fn install(&self, account: &Account) {
        self.send(Event::EditAccount(account.clone()));
        self.send(Event::Continue);
        // Partitions after the device's own system: the flow wants the word
        // for them, which the storage step has.
        if self.flow.as_ref().is_some_and(|flow| matches!(&flow.state, State::CreateAccount { env: Some(layout), erase_approved: false, .. } if !layout.outside.is_empty())) {
            self.send(Event::Approve(true));
            self.send(Event::Continue);
        }
    }
}

/// The account, typed while the device starts.
fn ask_account(ui: &Ui, known: Known, round: &mut Round, unit: &Unit) -> Result<(Account, String)> {
    let mut form = Form::new(known);
    if form.answered() {
        ui.answered("Account", &form.answer());
        return Ok((form.account(), form.answer()));
    }
    super::term::forget_typed();
    let mut redraw = true;
    let mut shown = (String::new(), false);
    loop {
        while round.step(None, Duration::ZERO)? {}
        let below = meanwhile(round, unit);
        if redraw || below != shown {
            ui.step("Account", |room| form.rows(room, (&below.0, below.1)));
            (redraw, shown) = (false, below);
        }
        let key = ui.key(Duration::from_millis(100));
        if key == Key::Nothing {
            continue;
        }
        redraw = true;
        match form.press(key) {
            Some(Ends::Done) => {
                ui.step_over("Account", Some(&form.answer()));
                return Ok((form.account(), form.answer()));
            }
            Some(Ends::Left) if !form.begun() || ui.leaves(LEAVE, "Leave") => {
                ui.step_over("Account", None);
                return Err(leave(ui, unit));
            }
            _ => {}
        }
    }
}

/// What the device does while the account is typed, and whether it needs
/// the person now.
fn meanwhile(round: &Round, unit: &Unit) -> (String, bool) {
    let flow = round.flow.as_ref();
    if flow.is_some_and(|flow| matches!(flow.state, State::UsbAccessNeeded)) {
        return ("Then this computer asks to allow USB access".into(), false);
    }
    if flow.is_some_and(|flow| flow.boot_stalled) {
        return (unit.says("Unplug the cable at your iPad and plug it back in"), true);
    }
    if flow.is_some_and(Flow::refusing) {
        return ("Unplug the devices you don't want to install on".into(), true);
    }
    match round.turn() {
        Turn::Waits if cfg!(target_os = "macos") => (unit.says("Your iPad is starting. If your Mac asks, click Allow"), false),
        Turn::Waits => (unit.says("Your iPad is starting"), false),
        // Said, with the way on, once the account is there.
        Turn::Failed(_) => (unit.says("Starting your iPad didn't work, it is tried again after this"), true),
        _ => (unit.says("Your iPad is ready"), false),
    }
}

/// The person leaves with the install system started: how the device gets
/// back to its own.
fn leave(ui: &Ui, unit: &Unit) -> Error {
    let back = unit.device.as_ref().map(|d| orchard_flow::restart_steps(d.sequence)).unwrap_or("restart it");
    ui.end(&format!("Nothing was changed. To get back to {}, {back}", unit.os));
    Error::new(Code::Refused, SAID)
}

/// Makes the room with the resize's own code; the device restarts into its
/// own system after it.
fn make_room(ui: &Ui, unit: &Unit, args: &InstallArgs, adds: (&str, Space)) -> Result<()> {
    let wanted = resize::Wanted { files: args.ramdisk_files.as_deref(), pongo: args.pongo.clone(), wait: args.wait, timeout: 300, adds: Some(adds), ..Default::default() };
    if args.demo.is_some() {
        dfu_steps::pretend_buttons(ui, &unit.global, unit.device.as_ref().expect("the demo's"))?;
        resize::pretend(ui, &wanted, &unit.os)?;
    } else {
        let device = unit.device.as_ref().ok_or_else(|| Error::new(Code::NoDevice, "which device it is isn't known"))?;
        if !resize::route_choices(device).contains(&orchard_flow::Helper::Ramdisk) {
            return Err(Error::new(Code::Unsupported, format!("{} on this {} is resized by an app", unit.os, orchard_flow::device_word())).hint("Run orchard resize, then install again."));
        }
        let first = unit.found.as_ref().ok_or_else(|| Error::new(Code::NoDevice, "the device isn't known"))?;
        // Its passcode and version as its own system said them.
        let found = Found { usb: first.usb.clone(), device: Some(device.clone()), ios: first.ios.clone(), ramdisk: None };
        let catalog = Catalog::open(&unit.global.data_dir()?)?;
        resize::ramdisk(&unit.global, &wanted, &catalog, ui, &found)?;
        // Ctrl-C ends the run again.
        ui.now(&format!("Restarting into {}", unit.os));
        install::wait_gone(&first.usb.location, Mode::Normal, Duration::from_secs(30));
    }
    resize::end_on_interrupt();
    Ok(())
}

/// The system written, started, and how to get to it.
fn finish(ui: &Ui, mut round: Round, release: &Release, account: Option<&Account>, demo: bool) -> Result<()> {
    let name = &release.name;
    let writing = format!("Installing {name}");
    let mut since: Option<Instant> = None;
    let (mut lost, mut warned) = (false, false);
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
            State::Installing { percent, streamed, link, .. } => {
                since.get_or_insert_with(Instant::now);
                let gone = matches!(link, Link::Lost);
                if gone && !lost {
                    ui.warn(for_device("The connection to your iPad dropped. Plug the cable back in, it goes on where it was."));
                }
                lost = gone;
                if *streamed {
                    ui.now(&format!("Finishing {name}"));
                } else if fetching.is_none() {
                    ui.percent(&writing, (*percent).into());
                }
            }
            State::InstallFailed { .. } => {
                let why = flow.install_problem.clone().unwrap_or_else(|| "the install system stopped".into());
                return Err(Error::new(Code::Io, format!("{name} couldn't be installed: {why}")).hint(flow.install_failed_text()));
            }
            State::Starting { .. } => break,
            State::DfuAgain { .. } | State::NotPrepared { .. } => return Err(Error::new(Code::DeviceChanged, for_device("your iPad left the install system")).hint("Run the install again.")),
            _ => {}
        }
        round.step(Some(ui), Duration::from_millis(100))?;
    }
    resize::end_on_interrupt();
    ui.done(&match since {
        Some(since) => format!("Installed {name} in {}", spoken(since.elapsed())),
        None => format!("Installed {name}"),
    });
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
            true => ui.done(&format!("{name} is running")),
            false => ui.warn(&format!("{name} hasn't said yet that it is up. Look at the screen of your {}.", orchard_flow::device_word())),
        }
    }
    if let Some(account) = account.filter(|account| account.ssh) {
        let alias = round.flow.as_ref().and_then(|flow| flow.ssh_name.clone());
        ui.answered("Sign in", &orchard_flow::ssh_command(&account.username, alias.as_deref()));
    }
    let erased = round.flow.as_ref().is_some_and(|flow| flow.whole_ipad);
    ui.end(&match erased {
        true => format!("{} Start it with orchard launch", for_device(orchard_flow::RESTART_WITHOUT_IPADOS)),
        false => "After a restart, start it with orchard launch".to_owned(),
    });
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
    let device = orchard_runtime::demo::device();
    orchard_flow::set_device_model(device.model);
    let name = brief(&device.name).to_owned();
    let os = orchard_flow::device_os().to_owned();
    ui.now("Connect your iPhone or iPad by USB");
    std::thread::sleep(Duration::from_millis(900));
    let runs = if case == DemoInstall::Existing { "Debian".to_owned() } else { format!("{os} 16.5") };
    ui.answered("Device", &format!("{name} · {runs}"));
    std::env::set_var(
        "ORCHARD_DEMO_ENV",
        match case {
            DemoInstall::Fresh | DemoInstall::Retry => "fresh",
            DemoInstall::Existing => "existing",
            DemoInstall::Several => "several",
            DemoInstall::Shrink | DemoInstall::Erase => "full",
        },
    );
    Unit { os, device: Some(device), global: global.clone(), found: None, installing: false, touch_id: true }
}

fn pretend_dfu(ui: &Ui, unit: &Unit, case: DemoInstall, way: Way) -> Result<()> {
    let device = unit.device.as_ref().expect("the demo's");
    std::env::remove_var("ORCHARD_DEMO_MODE");
    std::env::remove_var("ORCHARD_DEMO_RECOVERY");
    match way {
        Way::Asked => dfu_steps::pretend_way(ui, &unit.global, device, if case == DemoInstall::Existing { DemoDfu::Linux } else { DemoDfu::Ios })?,
        Way::Buttons => dfu_steps::pretend_buttons(ui, &unit.global, device)?,
        Way::Restarting => {
            std::env::set_var("ORCHARD_DEMO_RECOVERY", "1");
            dfu_steps::pretend_restarted(ui, &unit.global)?;
        }
    }
    // The install finds it there.
    std::env::set_var("ORCHARD_DEMO_MODE", "dfu");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(clap::Parser)]
    struct Line {
        #[command(flatten)]
        args: InstallArgs,
    }

    fn args(line: &[&str]) -> InstallArgs {
        use clap::Parser;
        Line::try_parse_from(std::iter::once(&"install").chain(line)).unwrap_or_else(|e| panic!("{e}")).args
    }

    #[test]
    fn what_scripts_and_special_installs_give_keeps_the_old_way() {
        for line in [&["debian"][..], &[], &["debian", "--no-split"], &["debian", "--ssh"], &["--demo=shrink"], &["debian", "--boot", "ibss"]] {
            assert!(takes(&args(line)), "{line:?}");
        }
        for line in [&["debian", "--split", "20"][..], &["debian", "--disk"], &["debian", "--yes"], &["debian", "--access", "ramdisk"], &["debian", "--no-kloader"], &["debian", "--remove-snapshot"]] {
            assert!(!takes(&args(line)), "{line:?}");
        }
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
