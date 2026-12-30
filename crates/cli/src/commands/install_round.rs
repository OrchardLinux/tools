//! One start of the installer's driver within `orchard install`, from the
//! device as it is to the install system, or to the device's own system with
//! our app in it: every state of the flow a person has something to do with,
//! in the look of [`super::prompts`].
use super::device_step::brief;
use super::install::{self, Exit};
use super::install_steps::{left, Start, Unit};
use super::prompts::numbered;
use super::prompts::{Key, Ui};
use super::split_bar::{in_gb, GB};
use super::storage::{Adds, Marked};
use super::{resize, term};
use orchard_cache::{Code, Error, Result};
use orchard_flow::assets::{Asset, AssetState};
use orchard_flow::recovery::{self, Part};
use orchard_flow::rules::{self, Next};
use orchard_flow::{for_device, Account, Event, Flow, Helper, Layout, Link, OsVersion, SnapshotOffer, Space, SplitCheck, State, Usbmuxd, UsbMode};
use orchard_runtime::disk_file::{Clash, DiskFile};
use orchard_runtime::driver::Running;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often iOS's root password is asked for.
const PASSWORDS: u32 = 3;

/// How long the device is off USB before the plug is asked for: between two
/// tries of the exploit it is gone for a moment, and must not be touched.
const OFF_USB: Duration = Duration::from_secs(20);

/// What a round is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    /// The install system, and the install.
    Install,
    /// The device's own system with the helper, which resizes it.
    Room(Helper),
}

/// What a start that takes too long needs from the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stuck {
    /// Nothing is on USB: the plug put in again at the device.
    Plug,
    /// macOS holds it back until Allow is clicked.
    Allow,
}

/// How far a start got.
pub enum Turn {
    Waits,
    /// The install system runs and read this storage.
    Ready(Layout),
    /// It writes, or finishes, an install begun before.
    Writes,
    Done,
    /// The start didn't work, and why.
    Failed(Option<String>),
}

/// How making room with an app ended.
pub enum Made {
    Room,
    /// No room, and everything on the device may go: what was named.
    Erase(Vec<String>),
    /// The start didn't work, or a restart came in between.
    Again(Option<String>),
}

/// What was said or asked already.
#[derive(Default)]
struct Told {
    /// The state shown last, with what of it changes the screen.
    state: Option<String>,
    usb_access: bool,
    others: usize,
    stalled: bool,
    locked: bool,
    slow: bool,
    stuck: Option<Stuck>,
    unresponsive: bool,
    usbmuxd: Option<Usbmuxd>,
    disk: bool,
    passwords: u32,
    signed_in: bool,
}

/// The installer's driver, and the flow it is in.
pub struct Round {
    pub handle: Running,
    flows: Receiver<Flow>,
    pub flow: Option<Flow>,
    goal: Goal,
    /// The mode a Found was answered for: once each.
    answered: Option<UsbMode>,
    /// The board whose steps into download mode were asked for.
    pub download: Option<String>,
    /// How a disk file's taken name is settled.
    disk: Sender<Clash>,
    /// The sign-in the flags give, once.
    sign_in: (Option<String>, Option<String>),
    /// The iOS version the device said while it ran it, or the flags give.
    ios: Option<OsVersion>,
    told: Told,
    /// Since when the device is off USB.
    off: Option<Instant>,
    /// Whether macOS holds a device back, looked up once a second.
    held: std::cell::Cell<Option<(Instant, bool)>>,
    /// The demo's start that doesn't work.
    fails: bool,
    since: Instant,
    demo: bool,
}

impl Round {
    pub fn begin(start: &Start, space: &Space, goal: Goal, known: Option<OsVersion>, fails: bool) -> Result<Round> {
        let args = start.args;
        let (disk, answers) = std::sync::mpsc::channel();
        let file = args.disk.as_ref().map(|file| DiskFile {
            file: file.clone(),
            clash: if args.replace { Clash::Replace } else if args.another { Clash::Another } else { Clash::Ask },
            answers: Some(Arc::new(Mutex::new(answers))),
        });
        let route = match goal {
            Goal::Install => None,
            Goal::Room(helper) => Some(resize::route_names(helper).1),
        };
        let options = install::flow_options(route, args.boot_route(), &args.tool, args.orchard.as_ref(), args.busy_cpu, !args.kdfu.no_kloader).map_err(|why| Error::new(Code::Unsupported, why))?;
        let password = args.apple_password_file.as_ref().filter(|_| route.is_some()).map(install::read_secret).transpose().map_err(|why| Error::new(Code::InvalidInput, why))?.filter(|password| !password.is_empty());
        let (handle, flows) = install::start_with(start.options(file), args.demo.is_some()).map_err(|e| Error::new(Code::Io, format!("the installer couldn't start: {e}")))?;
        let round = Round {
            handle: Running(handle),
            flows,
            flow: None,
            goal,
            answered: None,
            download: None,
            disk,
            sign_in: (args.apple_id.clone(), password),
            ios: args.ios.as_deref().and_then(install::ios_answer).or(match known {
                Some(OsVersion::Exact(version)) => Some(if version.0 < 15 { OsVersion::Below15 } else { OsVersion::AtLeast15 }),
                Some(OsVersion::Unknown) | None => None,
                answered => answered,
            }),
            told: Told::default(),
            off: None,
            held: Default::default(),
            fails,
            since: Instant::now(),
            demo: args.demo.is_some(),
        };
        round.send(Event::Space(*space));
        if let Some(options) = options {
            round.send(Event::SetOptions(options));
        }
        Ok(round)
    }

    pub fn send(&self, event: Event) {
        let _ = self.handle.events.send(event);
    }

    /// The next change within `wait`; false: none came. Without `ui` what a
    /// person has to do is left for [`Round::attend`].
    pub fn step(&mut self, ui: Option<&Ui>, wait: Duration) -> Result<bool> {
        if let Some(ui) = ui {
            let stuck = self.stuck();
            if stuck != self.told.stuck {
                match stuck {
                    Some(Stuck::Plug) => {
                        ui.warn(for_device(orchard_flow::START_LOST));
                        ui.now(for_device("Waiting for your iPad"));
                    }
                    Some(Stuck::Allow) => {
                        ui.allow_now();
                        ui.now(super::prompts::ALLOWING);
                    }
                    None => ui.now(for_device("Starting your iPad")),
                }
                self.told.stuck = stuck;
            }
        }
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
            State::Found { device, mode, .. } if self.goal == Goal::Install && !flow.refusing() && self.answered != Some(*mode) => {
                self.answered = Some(*mode);
                match mode {
                    // The install's worker opens it by itself.
                    UsbMode::Install => {}
                    UsbMode::PwnedDfu | UsbMode::M1n1 => self.send(Event::Continue),
                    // The person restarts it first (Round::found).
                    UsbMode::Installed => {}
                    // Its own jailbroken iOS takes it to kDFU.
                    mode if rules::kdfu_from_ios(&flow.options, device, *mode) => self.send(Event::Continue),
                    _ => {
                        self.send(Event::Skip);
                        self.send(Event::ConfirmSkip);
                    }
                }
            }
            _ => {}
        }
        self.off = if flow.at.is_none() { self.off.or(Some(Instant::now())) } else { None };
        self.flow = Some(flow);
        if let Some(ui) = ui {
            self.attend(ui)?;
        }
        Ok(true)
    }

    /// The device never came back from its start (`Flow::start_lost`), and
    /// what it needs.
    pub fn stuck(&self) -> Option<Stuck> {
        let long = if self.demo { Duration::from_secs(3) } else { OFF_USB };
        if !self.flow.as_ref().is_some_and(|flow| flow.start_lost(false)) || self.off.is_none_or(|since| since.elapsed() < long) {
            return None;
        }
        // The demo's device is on no USB.
        let held = !self.demo
            && match self.held.get() {
                Some((at, held)) if at.elapsed() < Duration::from_secs(1) => held,
                _ => {
                    let held = orchard_usb::holds_back();
                    self.held.set(Some((Instant::now(), held)));
                    held
                }
            };
        Some(if held { Stuck::Allow } else { Stuck::Plug })
    }

    /// Shows what the flow is at, and asks what it needs from the person;
    /// each once, however often it is called.
    pub fn attend(&mut self, ui: &Ui) -> Result<()> {
        let Some(flow) = self.flow.clone() else { return Ok(()) };
        self.around(ui, &flow)?;
        if flow.refusing() {
            return Ok(());
        }
        let now = key_of(&flow.state);
        if self.told.state.as_ref() == Some(&now) {
            return Ok(());
        }
        self.told.state = Some(now);
        match &flow.state {
            State::Connect => {
                if let Some(board) = self.download.take() {
                    self.send(Event::DownloadSteps(board));
                }
            }
            State::DownloadSteps { device } => return self.download_steps(ui, device),
            State::Found { device, mode, restart, .. } => return self.found(ui, &flow, device, *mode, *restart),
            State::CreateAccount { env: None, .. } => ui.now(for_device("Starting your iPad")),
            State::WaitPwned { failed, restarting, .. } => {
                if *failed > 0 {
                    ui.warn(for_device("That didn't work: your iPad started iPadOS again. Try again with your board."));
                }
                let kdfu = flow.state.device().is_some_and(|device| device.routes.kdfu);
                ui.now(for_device(match (kdfu, *restarting) {
                    (true, _) => "Put your iPad in kDFU mode",
                    (_, true) => "Your iPad restarts first, then use your board",
                    (_, false) => "Put your iPad in pwned DFU mode with your board",
                }));
            }
            State::EnteringKdfu { left: gone, problem, .. } => match problem {
                Some(why) => {
                    ui.warn(why);
                    let ways = [("Try again".to_owned(), format!("with {} running", orchard_flow::device_os())), ("Leave".to_owned(), String::new())];
                    if ui.choose("It didn't get into kDFU mode", &ways) != Some(0) {
                        return Err(left());
                    }
                    ui.now("Starting kloader");
                    self.send(Event::Retry);
                }
                None if *gone => ui.now("Waiting for it in kDFU mode, up to 10 minutes"),
                None if waits_for_ssh(&flow) => ui.now(orchard_runtime::kloader::SSH_WAITING),
                None => ui.now("Starting kloader"),
            },
            State::KdfuPassword { problem, .. } => {
                if let Some(why) = problem {
                    ui.warn(why);
                }
                self.told.passwords += 1;
                if self.told.passwords > PASSWORDS {
                    return Err(Error::new(Code::NeedsInput, "iOS turned the root password down").hint("Give it with --ios-password-file FILE, or add Orchard's key to root's authorized_keys."));
                }
                let some = |typed: &str| if typed.is_empty() { Err("Type iOS's root password".to_owned()) } else { Ok(()) };
                let password = ui.password("Root password of iOS", some).ok_or_else(left)?;
                self.send(Event::EditIosPassword(password.into()));
                self.send(Event::Continue);
            }
            State::Restarting { slow, .. } | State::WaitingForIpados { slow, .. } => {
                ui.now(for_device("Starting iPadOS"));
                if *slow && !std::mem::replace(&mut self.told.slow, true) {
                    ui.warn(for_device("Your iPad hasn't answered yet. If it shows the Lock Screen, unlock it."));
                }
            }
            State::HelperInstalling { .. } => ui.now(for_device("Putting Orchard Installer on your iPad, keep it unlocked")),
            State::HelperInstallFailed { reason, .. } => {
                ui.warn(reason);
                let ways = [("Try again".to_owned(), String::new()), ("Leave".to_owned(), "nothing was changed".to_owned())];
                if ui.choose("The app couldn't be installed", &ways) != Some(0) {
                    return Err(left());
                }
                self.told.signed_in = false;
                self.send(Event::Retry);
            }
            State::HelperSignIn { busy: true, .. } => ui.now("Signing in"),
            State::HelperSignIn { problem, .. } => {
                match problem {
                    Some(why) => ui.warn(why),
                    None if !std::mem::replace(&mut self.told.signed_in, true) => {
                        ui.tell(for_device("Your iPad takes the app only signed with an Apple ID. Your sign-in goes only to Apple. With a free Apple ID it lasts 7 days."));
                    }
                    None => {}
                }
                // The flags answer once; after a refusal it is asked.
                let some = |typed: &str| if typed.trim().is_empty() { Err("Type it, or press Esc to leave".to_owned()) } else { Ok(()) };
                let apple_id = match self.sign_in.0.take() {
                    Some(id) => id,
                    None => ui.text("Apple ID", some).ok_or_else(left)?,
                };
                // The next question names it.
                orchard_cache::runlog::secret(&apple_id);
                let password = match self.sign_in.1.take() {
                    Some(password) => password,
                    None => ui.password(&format!("Password for {}", apple_id.trim()), some).ok_or_else(left)?,
                };
                self.send(Event::EditSignIn { apple_id: apple_id.trim().to_owned().into(), password: password.into() });
                self.send(Event::Continue);
            }
            State::HelperCode { busy: true, .. } => ui.now("Checking the code"),
            State::HelperCode { problem, .. } => {
                if let Some(why) = problem {
                    ui.warn(why);
                }
                let some = |typed: &str| if typed.trim().is_empty() { Err("Type the code Apple sent to your devices".to_owned()) } else { Ok(()) };
                let code = ui.text("Code Apple sent to your devices", some).ok_or_else(left)?;
                orchard_cache::runlog::secret(&code);
                self.send(Event::EditCode(code.trim().to_owned().into()));
                self.send(Event::Continue);
            }
            State::HelperSteps { .. } => {
                let (steps, note) = install::helper_steps(flow.helper());
                let steps: Vec<String> = steps.iter().map(|step| for_device(step).to_owned()).collect();
                ui.steps(for_device("On your iPad"), &steps, for_device(note));
                ui.now(for_device("Waiting for Orchard Installer on your iPad"));
            }
            _ => {}
        }
        Ok(())
    }

    /// What can stand in the way whatever the state.
    fn around(&mut self, ui: &Ui, flow: &Flow) -> Result<()> {
        if matches!(flow.state, State::UsbAccessNeeded) && !std::mem::replace(&mut self.told.usb_access, true) {
            ui.warn("This computer needs to allow USB access for the device. Approving it asks for your password.");
            self.send(Event::Continue);
        }
        // The tool that starts it takes any device: only one may be there.
        let others = if flow.refusing() { flow.in_the_way().len() } else { 0 };
        if others != self.told.others {
            self.told.others = others;
            self.told.state = None;
            if others > 0 {
                let names: Vec<String> = flow.in_the_way().iter().map(|other| format!("{} · {}", other.name, other.mode)).collect();
                let in_use = flow.in_use();
                ui.warn(&format!("{}\n{}", in_use.as_ref().map_or(orchard_flow::SEVERAL_TITLE, |said| said.title), names.join("\n")));
                match in_use {
                    Some(_) => ui.now("Waiting for it to be free"),
                    None => ui.now("Unplug the ones you don't want to install on"),
                }
            }
        }
        if flow.boot_stalled != self.told.stalled {
            self.told.stalled = flow.boot_stalled;
            if self.told.stalled {
                ui.warn(for_device(super::prompts::REPLUG));
            }
        }
        if flow.unresponsive && flow.usbmuxd.is_none() && !std::mem::replace(&mut self.told.unresponsive, true) {
            ui.warn(orchard_runtime::usbmux::unresponsive_text());
        }
        let locked = matches!(flow.split_check, Some(SplitCheck::Locked)) && matches!(flow.state, State::Found { .. });
        if locked && !self.told.locked {
            ui.warn(for_device("Unlock your iPad and tap **Trust**."));
        }
        self.told.locked = locked;
        // Nothing reaches a device in iOS without usbmuxd.
        if flow.usbmuxd != self.told.usbmuxd {
            self.told.usbmuxd = flow.usbmuxd.clone();
            if let Some(problem) = &flow.usbmuxd {
                let (title, body) = problem.text();
                ui.warn(for_device(&body));
                if problem.command.is_some() {
                    let ways = [(if problem.installed { "Start it" } else { "Install it" }.to_owned(), "asks for your password".to_owned()), ("I do it myself".to_owned(), String::new())];
                    if ui.choose(title, &ways) == Some(0) {
                        self.send(Event::FixUsbmuxd);
                    }
                }
                ui.now("Waiting for usbmuxd");
            }
        }
        if let Some(path) = flow.disk_exists.as_ref().filter(|_| !self.told.disk) {
            self.told.disk = true;
            ui.tell(path);
            let ways = [("Another file beside it".to_owned(), String::new()), ("Replace it".to_owned(), "erases what is in it".to_owned())];
            let answer = match ui.choose("This disk file is there already", &ways) {
                None => return Err(left()),
                Some(1) if ui.erases(&["the system in this disk file".to_owned()]) => Clash::Replace,
                Some(_) => Clash::Another,
            };
            let _ = self.disk.send(answer);
            ui.now(for_device("Starting your iPad"));
        }
        Ok(())
    }

    /// The device as it was found, where the flow can't go on by itself, or
    /// goes on into its own system.
    fn found(&mut self, ui: &Ui, flow: &Flow, device: &orchard_flow::Device, mode: UsbMode, restart: bool) -> Result<()> {
        let view = rules::found(orchard_flow::App::Installer, &flow.options, device, mode, restart);
        if view.can_continue {
            let Goal::Room(_) = self.goal else { return Ok(()) };
            // "Which iPadOS is on it?", where the device can't say.
            if view.version_question {
                let os = match self.ios {
                    Some(os) => os,
                    None => {
                        let ways = [("15 or later".to_owned(), String::new()), ("12 to 14".to_owned(), String::new())];
                        match ui.choose(for_device("Which iPadOS is on it?"), &ways).ok_or_else(left)? {
                            0 => OsVersion::AtLeast15,
                            _ => OsVersion::Below15,
                        }
                    }
                };
                self.send(Event::SelectVersion(os));
            }
            // From pwned DFU mode the install would come next.
            self.send(if matches!(mode, UsbMode::PwnedDfu | UsbMode::M1n1) { Event::MakeRoom } else { Event::Continue });
            return Ok(());
        }
        if mode == UsbMode::Install && self.goal == Goal::Install {
            return Ok(());
        }
        match view.next {
            Next::PasscodeBlocksPalera1n => return Err(Error::new(Code::NeedsInput, "Turn off the passcode to use palera1n").hint(rules::passcode_message(device))),
            Next::VersionUnsupported if matches!(self.goal, Goal::Room(_)) => {
                return Err(Error::new(Code::Unsupported, for_device("This iPadOS version can't be resized yet")).hint("Supported devices: https://github.com/OrchardLinux/orchard/blob/main/docs/compatibility.md"));
            }
            Next::LinuxRunning => ui.warn(&orchard_flow::linux_running_text(device.model)),
            _ => {
                if view.board_notice {
                    ui.warn(for_device("Your iPad starts Linux through usbliter8: you need an RP2350 board with it, between your iPad and this computer."));
                }
                ui.warn(for_device(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(device.sequence))));
            }
        }
        ui.now(for_device("Waiting for it to start iPadOS"));
        Ok(())
    }

    /// The steps into download mode, until the device is there.
    fn download_steps(&mut self, ui: &Ui, device: &orchard_flow::Device) -> Result<()> {
        let title = orchard_flow::download_title(device);
        if let Some((title, body)) = orchard_flow::download_notice(device.model) {
            ui.warn(&format!("**{title}**\n{body}"));
        }
        let steps: Vec<String> = recovery::download_rows(device.model)
            .into_iter()
            .map(|(parts, _)| parts.into_iter().map(|part| match part { Part::Text(text) => text.replace("this window", "this"), Part::Button(name) => format!("**{name}**"), Part::Start => String::new() }).collect())
            .collect();
        term::forget_typed();
        ui.step(&title, |room| numbered(&steps, room));
        let began = Instant::now();
        loop {
            if let Err(e) = ui.waited(began) {
                ui.step_over(&title, None);
                return Err(e);
            }
            if self.step(None, Duration::from_millis(100))? && !self.flow.as_ref().is_some_and(|flow| matches!(flow.state, State::DownloadSteps { .. })) {
                ui.step_over(&title, Some("Ready"));
                return self.attend(ui);
            }
            if ui.key(Duration::from_millis(20)) == Key::Leave {
                ui.step_over(&title, None);
                return Err(left());
            }
        }
    }

    pub fn turn(&self) -> Turn {
        let Some(flow) = &self.flow else { return Turn::Waits };
        if self.fails && self.since.elapsed() > Duration::from_secs(3) {
            return Turn::Failed(None);
        }
        match &flow.state {
            State::CreateAccount { env: Some(layout), .. } | State::ConfirmErase { layout, .. } | State::NotPrepared { env: Some(layout), .. } => Turn::Ready(layout.clone()),
            State::Installing { .. } | State::InstallFailed { .. } => Turn::Writes,
            State::Starting { .. } => Turn::Done,
            State::DfuAgain { .. } => Turn::Failed(flow.start_problem.clone()),
            State::NotPrepared { .. } => Turn::Failed(None),
            _ => Turn::Waits,
        }
    }

    /// Whether the start goes on by itself from here: the account can be
    /// typed meanwhile.
    fn goes_on(&self) -> bool {
        match (self.turn(), self.flow.as_ref().map(|flow| &flow.state)) {
            (Turn::Waits, Some(State::CreateAccount { .. } | State::EnteringKdfu { left: true, problem: None, .. })) => true,
            (Turn::Waits, _) => false,
            _ => true,
        }
    }

    /// Until the start goes on without the person, or got somewhere.
    pub fn sets_out(&mut self, ui: &Ui) -> Result<()> {
        self.attend(ui)?;
        let began = Instant::now();
        while !self.goes_on() {
            ui.waited(began)?;
            self.step(Some(ui), Duration::from_millis(100))?;
        }
        Ok(())
    }

    /// Until the start got somewhere.
    pub fn wait(&mut self, ui: &Ui) -> Result<Turn> {
        let (mut told, mut fetching) = (false, false);
        // What came while the account was typed.
        self.told.state = None;
        self.attend(ui)?;
        loop {
            match self.turn() {
                Turn::Waits => {}
                turn => return Ok(turn),
            }
            self.step(Some(ui), Duration::from_millis(100))?;
            // The start waits for its own files first: said, with how far.
            let fetches = self.flow.as_ref().is_some_and(|flow| matches!(flow.state, State::CreateAccount { env: None, .. }) && !flow.boot_stalled && *flow.assets.get(Asset::PlatformLayer) == AssetState::Fetching);
            if fetches && self.told.stuck.is_none() {
                ui.percent(&Asset::PlatformLayer.downloading(), orchard_runtime::exec::fetch_percent(Asset::PlatformLayer).into());
            } else if fetching {
                ui.now(for_device("Starting your iPad"));
            }
            fetching = fetches;
            // macOS holds a new accessory back without a word here.
            if cfg!(target_os = "macos") && !told && self.since.elapsed() > Duration::from_secs(45) && self.flow.as_ref().is_some_and(|flow| matches!(flow.state, State::CreateAccount { .. })) {
                told = true;
                ui.allow_now();
            }
        }
    }

    /// The device's own system goes too, as approved: the disk as the
    /// install system then reads it.
    pub fn erase(&mut self, ui: &Ui) -> Result<Layout> {
        for event in [Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad] {
            self.send(event);
        }
        let asked = Instant::now();
        while !self.flow.as_ref().is_some_and(|flow| flow.whole_ipad) {
            if asked.elapsed() > Duration::from_secs(10) {
                return Err(Error::new(Code::Timeout, "the install system didn't take the whole storage").hint("Nothing was changed. Run the install again."));
            }
            self.step(None, Duration::from_millis(100))?;
        }
        // Read again: said as such, not as another start.
        self.told.state = self.flow.as_ref().map(|flow| key_of(&flow.state));
        loop {
            match self.turn() {
                Turn::Waits => drop(self.step(Some(ui), Duration::from_millis(100))?),
                Turn::Ready(layout) if layout.ipados_gb == 0 => return Ok(layout),
                _ => {
                    let flow = self.flow.as_ref();
                    let why = flow.and_then(|flow| flow.install_problem.clone().or(flow.start_problem.clone())).unwrap_or_else(|| "the install system stopped".into());
                    return Err(Error::new(Code::Io, why).hint("Nothing was changed. Run the install again."));
                }
            }
        }
    }

    /// The storage and what goes were approved: writes the system. The flow
    /// asks for what is erased once more ([`State::ConfirmErase`]).
    pub fn install(&self, account: &Account) {
        self.send(Event::EditAccount(account.clone()));
        self.send(Event::Continue);
    }

    /// The device came back in its own iOS after a failed install: an
    /// iPhone 5 does so by itself.
    pub fn back_in_ios(&self, id: &orchard_flow::DeviceId, limit: Option<Duration>) -> bool {
        matches!(install::wait_for_ios(&self.flows, id, limit), install::IosReturn::Back)
    }
}

/// Whether the installer waits for iOS's own SSH server.
fn waits_for_ssh(flow: &Flow) -> bool {
    flow.start_log.last().is_some_and(|line| line == orchard_runtime::kloader::SSH_WAITING)
}

/// A state and what of it changes the screen.
fn key_of(state: &State) -> String {
    let which = std::mem::discriminant(state);
    match state {
        State::Found { mode, restart, .. } => format!("{which:?} {mode:?} {restart}"),
        State::WaitPwned { failed, restarting, .. } => format!("{which:?} {failed} {restarting}"),
        State::EnteringKdfu { left, problem, .. } => format!("{which:?} {left} {problem:?}"),
        State::KdfuPassword { problem, .. } => format!("{which:?} {problem:?}"),
        State::Restarting { slow, .. } | State::WaitingForIpados { slow, .. } => format!("{which:?} {slow}"),
        State::HelperSignIn { problem, busy, .. } | State::HelperCode { problem, busy, .. } => format!("{which:?} {problem:?} {busy}"),
        State::CreateAccount { env, .. } => format!("{which:?} {}", env.is_some()),
        _ => format!("{which:?}"),
    }
}

/// What an install wants from a resize with an app.
pub struct Room<'a> {
    pub name: &'a str,
    pub space: Space,
    /// The GB for the new system, where the flags give them.
    pub size: Option<u32>,
    /// The flags approve what goes.
    pub yes: bool,
    pub remove_snapshot: bool,
}

/// Makes the room with the app `helper` starts on the device, on the same
/// storage screen as the ramdisk's resize. `erases`: asks for everything on
/// the device where there is no room, and returns what was named.
pub fn by_app(ui: &Ui, start: &Start, unit: &Unit, helper: Helper, wants: &Room, erases: &dyn Fn(&Layout) -> Option<Vec<String>>) -> Result<Made> {
    let mut round = Round::begin(start, &wants.space, Goal::Room(helper), unit.version(), false)?;
    ui.now(&unit.says("Looking for your iPad"));
    let made = room(ui, unit, &mut round, wants, erases);
    if made.is_err() {
        // Leaves a temporary iPadOS by restarting the device.
        round.send(Event::Quit);
        std::thread::sleep(Duration::from_secs(2));
    }
    resize::end_on_interrupt();
    made
}

fn room(ui: &Ui, unit: &Unit, round: &mut Round, wants: &Room, erases: &dyn Fn(&Layout) -> Option<Vec<String>>) -> Result<Made> {
    let os = &unit.os;
    let resizing = format!("Resizing {os}");
    // The size approved, while the snapshot is removed before it.
    let mut held: Option<u64> = None;
    let mut asked = false;
    let mut said: (Option<String>, Option<String>) = (None, None);
    let mut change = (0u64, 0u64);
    let mut since = Instant::now();
    let mut gone: Vec<String> = Vec::new();
    let mut warned = false;
    loop {
        round.step(Some(ui), Duration::from_millis(100))?;
        let Some(flow) = round.flow.clone() else { continue };
        if resize::INTERRUPTS.load(Ordering::SeqCst) > 0 && matches!(flow.state, State::Splitting { .. }) {
            if resize::INTERRUPTS.load(Ordering::SeqCst) > 1 {
                return Err(Error::new(Code::Refused, format!("{os} is still being resized on your {}", orchard_flow::device_word())).hint("Leave it connected and run the install again to see how it ends."));
            }
            if !std::mem::replace(&mut warned, true) {
                ui.warn(&format!("{os} is being resized. Press Ctrl-C again to leave anyway."));
            }
        }
        match &flow.state {
            State::ChooseSplit { layout, .. } => {
                if flow.snapshot_busy() {
                    ui.now(if flow.removing_snapshot { "Removing the snapshot" } else { for_device("Restarting your iPad without the snapshot") });
                    continue;
                }
                // Refused: why, and the storage again.
                if flow.snapshot_problem.is_some() && flow.snapshot_problem != said.0 {
                    said.0 = flow.snapshot_problem.clone();
                    ui.warn(&format!("The snapshot wasn't removed: {}", said.0.as_deref().unwrap_or_default()));
                    (asked, held) = (false, None);
                }
                if flow.split_problem.is_some() && flow.split_problem != said.1 {
                    said.1 = flow.split_problem.clone();
                    let why = said.1.clone().unwrap_or_default();
                    if wants.size.is_some() {
                        return Err(Error::new(Code::Refused, format!("{os} wasn't resized: {why}")));
                    }
                    ui.warn(&format!("{os} wasn't resized: {why}"));
                    (asked, held) = (false, None);
                }
                let offer = layout.snapshot_offer().map(|(_, offer)| offer);
                if asked && !(held.is_some() && offer.is_none()) {
                    continue;
                }
                let mut disk = resize::storage(layout, os);
                disk.removable = matches!(offer, Some(SnapshotOffer::Remove | SnapshotOffer::RestartAndRemove));
                disk.whole = true;
                disk.adds = Some(Adds { name: wants.name.to_owned(), needs: wants.space.minimum_gb(), recommends: wants.space.recommended_gb(), gets: orchard_flow::suggested_size(layout, &wants.space) });
                if !disk.has_room() {
                    if let Some(named) = flow.whole_ipad_offered().then(|| erases(layout)).flatten() {
                        return Ok(Made::Erase(named));
                    }
                    let spare = disk.total.saturating_sub(disk.least(disk.removable));
                    return Err(Error::new(Code::Refused, format!("{} needs {} GB, and {os} can spare {} GB", wants.name, wants.space.minimum_gb(), in_gb(spare))).hint(for_device("Delete some apps or files on your iPad, then install again.")));
                }
                let known = |going: &[String]| wants.yes || going.iter().all(|thing| gone.contains(thing));
                let at = match (held.take().filter(|bytes| *bytes >= disk.least(false)), wants.size) {
                    (Some(bytes), _) => Marked { size: super::split_bar::Chosen { bytes, ..Default::default() }, removing: false },
                    (None, Some(new)) => {
                        let bytes = disk.total.saturating_sub(u64::from(new) * GB);
                        let removing = disk.removable && (wants.remove_snapshot || bytes < disk.least(false));
                        if bytes < disk.least(removing) {
                            return Err(Error::new(Code::InvalidInput, format!("{os} can spare {} GB, not {new}", in_gb(disk.total - disk.least(removing)))).hint("Nothing was changed."));
                        }
                        let going = disk.erased(removing);
                        if !known(&going) && !(going.len() == 1 && removing && wants.remove_snapshot) && !ui.erases(&going) {
                            return Err(left());
                        }
                        ui.answered("Storage", &disk.change(bytes));
                        Marked { size: super::split_bar::Chosen { bytes, ..Default::default() }, removing }
                    }
                    (None, None) => ui.storage(&disk, None, known).ok_or_else(left)?,
                };
                if gone.is_empty() {
                    gone = disk.erased(at.removing);
                }
                asked = true;
                if at.removing {
                    held = Some(at.size.bytes);
                    round.send(if offer == Some(SnapshotOffer::RestartAndRemove) { Event::RestartSnapshot } else { Event::RemoveSnapshot });
                    ui.now("Removing the snapshot");
                    continue;
                }
                change = (disk.now, at.size.bytes);
                since = Instant::now();
                ui.now(&resizing);
                resize::guard_interrupt();
                round.send(Event::SetOmarchySize(disk.new_whole(at.size.bytes)));
                round.send(Event::Approve(true));
                round.send(Event::Continue);
                // Partitions after it: the flow asks once more for them.
                if !layout.outside.is_empty() {
                    round.send(Event::Continue);
                }
            }
            State::Splitting { link, progress, .. } => {
                if matches!(link, Link::Lost) {
                    ui.now(&format!("{resizing}, reconnecting to your {}", orchard_flow::device_word()));
                } else if let Some(progress) = progress {
                    ui.percent(&resizing, progress.percent());
                }
            }
            State::SplitDone { omarchy_gb, .. } => {
                let took = super::prompts::spoken(since.elapsed());
                ui.done(&match change {
                    // Watched to its end from an earlier run.
                    (0, 0) => format!("Resized {os}"),
                    (before, after) if in_gb(before) == in_gb(after) => format!("{os} has {} GB already", in_gb(after)),
                    (before, after) => format!("Resized {os} from {} GB to {} GB in {took}", in_gb(before), in_gb(after)),
                });
                if round.demo {
                    std::env::set_var("ORCHARD_DEMO_ENV", "fresh");
                    std::env::set_var("ORCHARD_DEMO_ROOM", omarchy_gb.to_string());
                }
                return Ok(Made::Room);
            }
            State::SplitInterrupted { record, .. } => {
                let app = flow.helper().is_some_and(Helper::is_app);
                if !std::mem::replace(&mut asked, true) {
                    ui.warn(for_device(&format!("Your iPad restarted while iPadOS was being resized.\n{}", orchard_flow::resume::interrupted_terminal_text(record, app, wants.name))));
                }
                if !app {
                    return Ok(Made::Again(None));
                }
                ui.now(for_device("Waiting for Orchard Installer on your iPad"));
            }
            State::SplitStopped { record, .. } => {
                let text = orchard_flow::resume::stopped_text(record, false, orchard_flow::resume::LogWord::Send, wants.name);
                return Err(Error::new(Code::Io, format!("{os} couldn't be resized")).hint(for_device(&text)));
            }
            State::DfuAgain { .. } => return Ok(Made::Again(flow.start_problem.clone())),
            _ => {}
        }
    }
}
