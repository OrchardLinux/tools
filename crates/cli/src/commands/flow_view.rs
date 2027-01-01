//! What the terminal shows of a flow: `view` makes the one step that is
//! open from the flow, the program and the sub-question that is up, and
//! `act` makes the events of an answer. Both are pure: nothing here looks
//! at USB, the network or the clock, and nothing draws. The loop
//! ([`super::flow_loop`]) draws the step, gives it the keys and sends the
//! events; it knows nothing of its own about the device.
//!
//! A step's `key` says which question it is. While the key stays, the
//! question stays open and only what it shows changes; when the flow moves
//! on and the key changes, the question ends, answered or not.
use super::account_step::Known;
use super::device_step::brief;
use super::storage::{Marked, Place, Storage};
use super::{step_account, step_device, step_dfu, step_end, step_found, step_helper, step_start, step_storage, step_system};
use orchard_cache::{Code, Error};
use orchard_flow::assets::Asset;
use orchard_flow::{Account, App, Device, Event, Flow, Helper, OsVersion, State, UsbMode};

/// Where a program's run ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndsAt {
    /// The system runs (`install`, `launch`).
    #[default]
    Started,
    /// The device is in DFU mode, and nothing starts there (`dfu enter`).
    Dfu,
    /// Room is made (`resize`).
    Room,
}

/// A command as the loop runs it: which flow, and what its flags answer.
#[derive(Debug, Clone)]
pub struct Program {
    pub app: App,
    pub answers: Answers,
    pub ends: EndsAt,
    /// A scripted device: what a real run says only when this computer
    /// asks (Allow) is said as the recordings have it.
    pub demo: bool,
    /// The seconds a started system is listened to for its "ready".
    pub ready: u64,
}

/// What the flags answer: each is the answer to one question, which is
/// then not asked.
#[derive(Debug, Clone, Default)]
pub struct Answers {
    /// --yes: what has a recommended answer takes it.
    pub yes: bool,
    /// --channel.
    pub channel: Option<String>,
    /// --split [GB], --no-split, --remove-snapshot.
    pub split: Option<Option<u32>>,
    pub no_split: bool,
    pub remove_snapshot: bool,
    /// --access ROUTE and its short forms.
    pub access: Option<Helper>,
    /// --ios.
    pub ios: Option<OsVersion>,
    /// --apple-id, --apple-password-file: once each.
    pub apple_id: Option<String>,
    pub apple_password: Option<String>,
    /// --password-file, --pin-file, --ssh / --no-ssh.
    pub password: Option<String>,
    pub pin: Option<String>,
    pub ssh: Option<bool>,
    /// --usb-debugging: the yes above was said for that way in.
    pub usb_debugging: bool,
    /// --disk.
    pub disk: bool,
    /// --device BOARD, for a board USB shows only in its download mode.
    pub board: Option<String>,
    /// --kernel: the platform and boards a kernel built here is for.
    pub kernel: Option<(String, Vec<String>)>,
    /// launch --entry: the one entry to start.
    pub entry: Option<String>,
    /// resize --erase-linux: the partitions after the own system may go.
    pub erase_linux: bool,
    /// `launch`: this computer can sign in to an installed system with
    /// `orchard shell` (an install of its own left it the user and the
    /// key). Not an answer: what the command found before the run.
    pub signs_in: bool,
    /// Nobody is at a terminal: what the flags don't answer can't be asked.
    pub script: bool,
}

/// The sub-question of a flow screen that is up, as the window keeps its
/// dialogs beside the flow: nothing about the device.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Local {
    /// "Choose a system": the system is taken, its version is asked.
    pub version: bool,
    /// Found's storage question.
    pub found: FoundAsk,
    /// `resize`: the way with an app that was chosen, the command's own
    /// from there.
    pub away: Option<Helper>,
    /// The step that asked to unplug the other devices, by its title.
    pub unplug: Option<String>,
    /// The account's form: not yet, open, or answered.
    pub account: AccountAt,
    /// The storage as the install system read it.
    pub place: PlaceAt,
    /// The split screen.
    pub split: SplitAt,
    /// kDFU was chosen where DFU mode is possible too.
    pub kdfu: bool,
    /// How often iOS's root password was asked for.
    pub passwords: u32,
    /// The Apple ID typed, for its password's question.
    pub apple_id: Option<String>,
    /// The flags' sign-in was given once.
    pub signed_in: bool,
    /// "Starting your iPad didn't work" was answered with Try again.
    pub retried: bool,
    /// Seconds into the step that counts (the loop's clock): the DFU
    /// steps' countdown.
    pub seconds: f32,
    /// The usbmuxd question was answered.
    pub usbmuxd_asked: bool,
    /// The disk file's question was answered.
    pub disk_asked: bool,
    /// "Replace it" was chosen: the word for what that erases is open.
    pub disk_replace: bool,
    /// The launcher: a system is installed in this run.
    pub installs: bool,
    /// Where the system goes was said before the device left its system.
    pub placed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FoundAsk {
    /// Split, erase or skip.
    #[default]
    Wish,
    /// The word for the device's own system.
    Erase,
    /// Room is made: by which way.
    Route,
    /// The way is chosen: on to it.
    Go,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AccountAt {
    #[default]
    NotYet,
    Asking,
    Done,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaceAt {
    #[default]
    Screen,
    /// The word for everything on the device.
    EraseAll,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SplitAt {
    /// The marks as they were approved, while the flow does what they say.
    pub marked: Option<Marked>,
    /// The word for everything, asked where there is no room.
    pub erase: bool,
    /// What the resize takes was named and approved.
    pub named: Vec<String>,
    /// The size as it was, and as it was approved.
    pub change: Option<(u64, u64)>,
}

/// Which question a step is, for its answer's way back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepId {
    Connect,
    Device,
    Wait,
    System,
    Version,
    Wish,
    SkipConfirm,
    EraseOwn,
    Route,
    PasscodeHistory,
    IosVersion,
    Usbmuxd,
    DiskExists,
    /// A file the step waits for couldn't be fetched: once more, or leave.
    FetchFailed,
    /// DFU mode or kDFU, on a device that starts from both.
    StartWay,
    DfuWay,
    DfuList,
    DfuFailed,
    LinuxPassword,
    LinuxSilent,
    StartFailed,
    KdfuPassword,
    KdfuFailed,
    Download,
    HelperFailed,
    AppleId,
    ApplePassword,
    AppleCode,
    Split,
    SplitErase,
    NoRoomToSplit,
    Account,
    Place,
    EraseAll,
    ConfirmErase,
    NoRoom,
    Entry,
    NothingInstalled,
    End,
}

/// What turns on the last line while nothing is asked.
#[derive(Debug, Clone, PartialEq)]
pub enum Live {
    Now(String),
    /// What goes on, and its part.
    At(String, String),
    Percent(String, u32),
    /// A download, whose percent the loop reads from the executor.
    Fetching(String, Asset),
}

/// Something that stays above the open step.
#[derive(Debug, Clone, PartialEq)]
pub struct Said {
    /// Said once a run per key.
    pub key: String,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// A warning; `**words**` are bold.
    Warn(String),
    /// A step with nothing to ask: its title and what it is.
    Answered(String, String),
    /// A paragraph.
    Tell(String),
    /// What the person does away from this computer, and a note.
    Steps(String, Vec<String>, String),
    /// The run's one result, in the gradient, with how long the loop
    /// measured it to take.
    Achieved(String),
    /// What the run made on its way (a resize); `true`: with how long
    /// the loop measured it to take ("… in 12 seconds").
    Done(String, bool),
}

pub use super::dfu_steps::Row;

/// What is asked.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    Nothing,
    /// One of a list whose rows may be greyed; the lit row's moves are told.
    List { title: String, rows: Vec<(String, String, Option<String>)>, asks: Vec<usize>, on: usize },
    /// One of a few, each with a hint.
    Select { title: String, rows: Vec<(String, String)>, on: usize },
    /// A short list that leaves nothing behind; with `told` it warns.
    Pick { title: String, told: Vec<String>, names: Vec<String> },
    /// The word for `things` to go; `above`: the step it belongs to, which
    /// stays with it once the word is typed (its title and answer).
    Erase { things: Vec<String>, notes: Vec<String>, above: Option<(String, String)> },
    /// A line typed, unseen where `secret`; `problem`: why the last one
    /// wasn't taken. `stays`: it stays open until the flow answers.
    /// `busy`: the flow is trying what was typed.
    Line { title: String, secret: bool, problem: Option<String>, stays: bool, busy: bool },
    Account { known: Known, needs: Option<String> },
    /// Where the system goes; `true`: what that erases is asked for by
    /// the flow afterwards, not with it.
    Place(Place, bool),
    Storage { disk: Storage, from: Option<Marked>, approved: Vec<String> },
    /// The steps with the buttons: row `at` is lit, `done` of its time over.
    Steps { title: String, rows: Vec<Row>, at: Option<usize>, done: f32, note: Option<String>, enter: bool, numbered: bool },
    /// A try that failed: why, and Enter for the next one.
    Failed { why: String },
}

/// An answer, or a key at a step that stays open.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The row taken.
    Row(usize),
    /// The lit row moved (the question stays).
    Moved(usize),
    /// Esc.
    Left,
    /// The word was typed.
    Word,
    Typed(String),
    Account(Account),
    Install,
    Resize,
    EraseAll,
    /// The bars screen's disk file.
    Disk,
    Marked(Marked),
    Enter,
    Char(char),
}

/// How a run ends.
#[derive(Debug, Clone)]
pub enum End {
    /// What it was for is done: the frame closes over this.
    Done(Close),
    /// The person left: the last line.
    Left(String),
    /// What the run was for is reached: the last line.
    Reached(String),
    /// Room is made by a way that isn't the flow's here (`resize` with an
    /// app): the command goes on with it by itself.
    Route(Helper),
    Failed(Error),
}

/// The frame's end: a sentence, commands with what each is for, a note.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Close {
    pub says: String,
    pub commands: Vec<(&'static str, String)>,
    pub note: String,
    /// A warning before it.
    pub warns: Option<String>,
    /// The system runs from this disk file, served until it shuts down.
    pub serves: Option<String>,
}

/// What an answer does.
#[derive(Debug, Clone, Default)]
pub struct Act {
    pub send: Vec<Event>,
    pub local: Option<Local>,
    pub said: Vec<Said>,
    pub end: Option<End>,
    /// The disk file's taken name, settled beside the events.
    pub clash: Option<orchard_runtime::disk_file::Clash>,
}

impl Act {
    pub fn send(events: impl IntoIterator<Item = Event>) -> Act {
        Act { send: events.into_iter().collect(), ..Act::default() }
    }

    pub fn local(local: Local) -> Act {
        Act { local: Some(local), ..Act::default() }
    }

    pub fn with(mut self, local: Local) -> Act {
        self.local = Some(local);
        self
    }

    pub fn says(mut self, key: &str, title: &str, answer: &str) -> Act {
        self.said.push(Said { key: key.to_owned(), what: What::Answered(title.to_owned(), answer.to_owned()) });
        self
    }

    pub fn ends(end: End) -> Act {
        Act { end: Some(end), ..Act::default() }
    }

    /// The person left at a question, with nothing done to the device.
    pub fn left() -> Act {
        Act::ends(End::Left("Nothing was changed".to_owned()))
    }
}

/// Ctrl-C while the step is open doesn't end the run at once.
#[derive(Debug, Clone)]
pub struct Guard {
    /// Said at the first.
    pub warns: String,
    /// Sent at the second.
    pub send: Vec<Event>,
    /// The live line then.
    pub now: Option<String>,
    /// How the run ends at the second; None: as the flow says.
    pub fails: Option<Error>,
}

/// The one step that is open.
#[derive(Debug, Clone)]
pub struct Step {
    pub id: StepId,
    pub key: String,
    pub ask: Ask,
    pub live: Option<Live>,
    /// Warnings that stand while their reason does: each is said when it
    /// comes up, and again when it comes up anew.
    pub notices: Vec<Said>,
    /// What stays above the step, said once a run.
    pub said: Vec<Said>,
    /// Events that go out without a key, once while this is the step: a
    /// flag's answer, or the one thing the flow's screen offers.
    pub send: Vec<Event>,
    /// Keys beside the question's own.
    pub keys: Vec<(char, Vec<Event>)>,
    pub end: Option<End>,
    /// The device is waited for here: `--wait` ends the run.
    pub waits: bool,
    pub guard: Option<Guard>,
    /// What stands as the step's answer when the flow moves on by itself.
    pub passed: Option<String>,
    /// What the loop's clock counts: it starts anew when this changes
    /// ([`Local::seconds`]).
    pub clock: Option<String>,
    /// What is kept beside the flow from this step on.
    pub local: Option<Local>,
    /// What turns says what the run waits for that is usually there at
    /// once (a list, a release): said only once it has been half a second.
    pub late: bool,
}

impl Step {
    pub fn new(id: StepId, key: impl Into<String>) -> Step {
        Step { id, key: key.into(), ask: Ask::Nothing, live: None, notices: Vec::new(), said: Vec::new(), send: Vec::new(), keys: Vec::new(), end: None, waits: false, guard: None, passed: None, clock: None, local: None, late: false }
    }

    /// Nothing is asked: this turns on the last line.
    pub fn waiting(key: impl Into<String>, now: impl Into<String>) -> Step {
        Step::new(StepId::Wait, key).now(now)
    }

    /// Nothing is asked while something is read that is usually there at
    /// once: said once the person would look at nothing for half a second.
    pub fn reading(key: impl Into<String>, what: impl Into<String>) -> Step {
        let mut step = Step::waiting(key, what);
        step.late = true;
        step
    }

    pub fn now(mut self, text: impl Into<String>) -> Step {
        self.live = Some(Live::Now(text.into()));
        self
    }

    pub fn live(mut self, live: Live) -> Step {
        self.live = Some(live);
        self
    }

    pub fn ask(mut self, ask: Ask) -> Step {
        self.ask = ask;
        self
    }

    pub fn sends(mut self, events: impl IntoIterator<Item = Event>) -> Step {
        self.send.extend(events);
        self
    }

    pub fn notice(mut self, key: &str, text: impl Into<String>) -> Step {
        self.notices.push(Said { key: key.to_owned(), what: What::Warn(text.into()) });
        self
    }

    pub fn answered(mut self, key: &str, title: &str, answer: impl Into<String>) -> Step {
        self.said.push(Said { key: key.to_owned(), what: What::Answered(title.to_owned(), answer.into()) });
        self
    }

    pub fn says(mut self, key: &str, what: What) -> Step {
        self.said.push(Said { key: key.to_owned(), what });
        self
    }

    pub fn for_device(mut self) -> Step {
        self.waits = true;
        self
    }

    pub fn ends(end: End) -> Step {
        let mut step = Step::new(StepId::End, "end");
        step.end = Some(end);
        step
    }

    pub fn fails(error: Error) -> Step {
        Step::ends(End::Failed(error))
    }
}

/// What a step file gets to look at.
pub struct Cx<'a> {
    pub flow: &'a Flow,
    pub program: &'a Program,
    pub local: &'a Local,
}

impl Cx<'_> {
    pub fn device(&self) -> Option<&Device> {
        self.flow.state.device()
    }

    /// TEXT, written for an iPad, for the flow's device.
    pub fn says(&self, text: &str) -> String {
        match self.device() {
            Some(device) => orchard_flow::for_model(device.model, text),
            None => text.replace("iPadOS", "iOS").replace("iPad", "device"),
        }
    }

    /// The device's own system: "iPadOS".
    pub fn os(&self) -> &'static str {
        self.device().map_or("iOS", |device| orchard_flow::model_os(device.model))
    }

    /// "iPad".
    pub fn word(&self) -> &'static str {
        self.device().map_or("device", |device| orchard_flow::model_word(device.model))
    }

    /// The system that is installed, by orchard's list or, where it is
    /// none of it, by its release.
    pub fn system(&self) -> String {
        let flow = self.flow;
        let listed = match &flow.system {
            Some(chosen) => flow.systems.iter().find(|s| s.id == chosen.id),
            None => None,
        };
        match (listed, &flow.release) {
            (Some(system), _) => system.name.clone(),
            (None, Some(release)) => release.name.clone(),
            (None, None) => "the system".to_owned(),
        }
    }

    /// The mode the flow's device is in on USB; None: off it.
    pub fn at(&self) -> Option<UsbMode> {
        self.flow.ctx().at
    }

    pub fn yes(&self) -> bool {
        self.program.answers.yes
    }

    pub fn installer(&self) -> bool {
        self.flow.app_for(self.program.app) == App::Installer || self.local.installs
    }

    /// How the device gets back to its own system, for a run left after
    /// it left it.
    pub fn back(&self) -> String {
        let how = self.device().map_or("restart it", |device| orchard_flow::restart_steps(device.sequence));
        format!("Nothing was changed. To get back to {}, {how}", self.os())
    }
}

/// The step that is open for `flow`.
pub fn view(flow: &Flow, program: &Program, local: &Local) -> Step {
    let cx = Cx { flow, program, local };
    let mut step = match stops(&cx) {
        Some(step) => step,
        None => screen(&cx),
    };
    step_device::around(&cx, &mut step);
    step
}

/// What ends a run whatever the state: a download that failed for good,
/// the device held by another orchard.
fn stops(cx: &Cx) -> Option<Step> {
    let flow = cx.flow;
    // A file the present step waits for: once more, or the run ends with
    // it. One that nothing waits for is the flow's to fetch again.
    if let Some((error, title, text)) = fetch_failed(cx) {
        // Nobody answers: it ends the run.
        if cx.program.answers.script || cx.yes() {
            return Some(Step::ends(End::Failed(error)));
        }
        let key = format!("fetch failed {}", error.hint.as_deref().unwrap_or_default());
        return Some(Step::new(StepId::FetchFailed, key).ask(Ask::Pick { title: title.to_owned(), told: vec![text], names: vec!["Try again".into(), "Leave".into()] }));
    }
    let refusal = flow.lock_refused.as_ref()?;
    let (said, hint) = refusal.split_once('\n').unwrap_or((refusal, ""));
    let error = Error::new(Code::Locked, said);
    Some(Step::ends(End::Failed(if hint.is_empty() { error } else { error.hint(hint) })))
}

/// The file that failed and that the present step waits for: how the run
/// ends with it, and what is said of it.
fn fetch_failed(cx: &Cx) -> Option<(Error, &'static str, String)> {
    let (asset, cause, why) = cx.flow.waited_failure()?;
    let (title, text) = cause.copy(&asset.what());
    let code = if cause == orchard_flow::Cause::Network { Code::Network } else { Code::Io };
    Some((Error::new(code, format!("{title}. {text}")).hint(format!("{asset:?}: {why}")), title, text))
}

fn screen(cx: &Cx) -> Step {
    // DFU mode is where a run that only goes there ends.
    if let (EndsAt::Dfu, State::Found { device, mode: UsbMode::Dfu | UsbMode::PwnedDfu, .. }) = (cx.program.ends, &cx.flow.state) {
        // No program can open it before Allow is clicked: not over yet.
        if cx.flow.waits_for_allow() {
            return Step::waiting("dfu allow", step_device::ALLOWING);
        }
        return Step::ends(End::Reached(format!("{} is in DFU mode", short(device))));
    }
    // --usb-debugging for a system whose way in is SSH: said once its release is read.
    if let Some(step) = step_account::wrong_way(cx) {
        return step;
    }
    // The account is typed while the device starts, whatever that takes.
    if let Some(step) = step_account::asking(cx) {
        return step;
    }
    match &cx.flow.state {
        State::Connect | State::Several { .. } | State::Unsupported { .. } | State::UsbAccessNeeded => step_device::step(cx),
        State::ChooseSystem { .. } => step_system::step(cx),
        State::Found { .. } => step_found::step(cx),
        State::Restarting { .. } | State::DfuAgain { .. } | State::WaitPwned { .. } | State::EnteringKdfu { .. } | State::KdfuPassword { .. } | State::DownloadSteps { .. } => step_dfu::step(cx),
        State::HelperInstalling { .. } | State::HelperSignIn { .. } | State::HelperCode { .. } | State::HelperInstallFailed { .. } | State::HelperSteps { .. } | State::WaitingForIpados { .. } => step_helper::step(cx),
        State::ChooseSplit { .. } | State::Splitting { .. } | State::SplitDone { .. } | State::SplitInterrupted { .. } | State::SplitStopped { .. } => step_storage::step(cx),
        State::CreateAccount { .. } | State::ConfirmErase { .. } | State::NotPrepared { .. } => step_account::step(cx),
        State::Installing { .. } | State::InstallFailed { .. } | State::Starting { .. } => step_end::step(cx),
        State::Launching { .. } | State::ChooseEntry { .. } | State::NothingInstalled { .. } => step_start::step(cx),
    }
}

/// What `answer` to `step` does.
pub fn act(flow: &Flow, program: &Program, local: &Local, step: &Step, answer: Answer) -> Act {
    let cx = Cx { flow, program, local };
    // A key beside the question's own.
    if let Answer::Char(c) = &answer {
        if let Some((_, events)) = step.keys.iter().find(|(key, _)| key.eq_ignore_ascii_case(c)) {
            return Act::send(events.clone());
        }
    }
    use StepId::*;
    // The lit row moving is an answer only where the flow follows it.
    if matches!(answer, Answer::Moved(_)) && !matches!(step.id, System | Version | Entry) {
        return Act::default();
    }
    match step.id {
        FetchFailed => match (answer, fetch_failed(&cx)) {
            (Answer::Row(0), _) => Act::send([Event::RetryAssets]),
            (_, Some((error, ..))) => Act::ends(self::End::Failed(error)),
            (_, None) => Act::default(),
        },
        Connect | Device | Usbmuxd | DiskExists | Wait | End => step_device::act(&cx, step, answer),
        System | Version => step_system::act(&cx, step, answer),
        Wish | SkipConfirm | EraseOwn | Route | PasscodeHistory | IosVersion => step_found::act(&cx, step, answer),
        StartWay | DfuWay | DfuList | DfuFailed | LinuxPassword | LinuxSilent | StartFailed | KdfuPassword | KdfuFailed | Download => step_dfu::act(&cx, step, answer),
        HelperFailed | AppleId | ApplePassword | AppleCode => step_helper::act(&cx, step, answer),
        Split | SplitErase | NoRoomToSplit => step_storage::act(&cx, step, answer),
        Account | Place | EraseAll | ConfirmErase | NoRoom => step_account::act(&cx, step, answer),
        Entry | NothingInstalled => step_start::act(&cx, step, answer),
    }
}

/// Whether a step the flow left by itself was passed: the device got
/// where the step took it (DFU mode, download mode), and what stands as
/// its answer then. None: it went away, and what comes next says why.
pub fn passed(step: &Step, next: &Flow) -> Option<String> {
    let there = matches!(next.state, State::Found { mode: UsbMode::Dfu | UsbMode::PwnedDfu, .. });
    let on = !there && matches!(next.state, State::Connect | State::Several { .. } | State::Unsupported { .. } | State::Found { .. } | State::DfuAgain { .. } | State::DownloadSteps { .. });
    step.passed.clone().filter(|_| !on)
}

/// `local` for `flow`: a sub-question goes with the screen it belongs to.
pub fn settle(local: &Local, flow: &Flow) -> Local {
    let mut local = local.clone();
    if !matches!(flow.state, State::ChooseSystem { .. }) {
        local.version = false;
    }
    if !matches!(flow.state, State::Found { .. }) {
        (local.away, local.unplug) = (None, None);
        local.found = FoundAsk::Wish;
    }
    if !matches!(flow.state, State::CreateAccount { .. } | State::NotPrepared { .. } | State::ConfirmErase { .. }) {
        local.place = PlaceAt::Screen;
    }
    if !matches!(flow.state, State::ChooseSplit { .. }) {
        local.split.erase = false;
    }
    if !matches!(flow.state, State::ChooseSplit { .. } | State::Splitting { .. } | State::SplitDone { .. }) {
        local.split = SplitAt::default();
    }
    if !matches!(flow.state, State::DfuAgain { .. }) {
        local.retried = false;
    }
    if !matches!(flow.state, State::HelperSignIn { .. } | State::HelperCode { .. }) {
        local.apple_id = None;
    }
    local
}

/// The name a device goes by in a step: without its generation.
pub fn short(device: &Device) -> &str {
    brief(&device.name)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use orchard_flow::recovery::{Phase, Run};
    use orchard_flow::{Again, Layout, Link, SplitRecord};

    pub fn program(app: App) -> Program {
        Program { app, answers: Answers::default(), ends: EndsAt::Started, demo: false, ready: 0 }
    }

    pub fn device() -> Device {
        // (Not the played case's device: another test may play one now.)
        let mut device = orchard_runtime::demo::the_ipad();
        device.os = OsVersion::Exact(orchard_flow::Version(16, 5, 0));
        device
    }

    /// A flow of the terminal's install in `state`, its system settled.
    pub fn flow(state: State) -> Flow {
        let mut flow = Flow::new();
        flow.options.wait_for_start = true;
        flow.at = state.device().map(|device| (device.id.clone(), UsbMode::Normal));
        flow.release = Some(orchard_flow::ReleaseInfo { name: "Omarchy A".into(), account_user: Some("tablet".into()), account_pin: true, ..Default::default() });
        flow.state = state;
        flow
    }

    /// A storage with a Debian after iPadOS, which an install replaces.
    pub fn existing() -> Layout {
        let part = |name: &str, filesystem: &str, gb: u32| orchard_flow::Partition { name: name.into(), filesystem: filesystem.into(), gb };
        let goes = orchard_flow::Goes { bytes: 31_000_000_000, replaces: Some(1), boot: Some(0) };
        Layout { total_gb: 128, ipados_gb: 96, outside: vec![part("BOOT", "FAT32", 1), part("Debian", "ext4", 31)], goes: Some(goes), outside_bytes: 32_000_000_000, ..layout() }
    }

    fn layout() -> Layout {
        Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }
    }

    /// Every state there is. The match below has no catch-all: a state
    /// added to the flow doesn't compile until it is listed here.
    fn every_state() -> Vec<State> {
        let d = device;
        let record = SplitRecord { running: true, interrupted: false, approved_apfs_bytes: 96_000_000_000, splittable_bytes: 128_000_000_000, apfs_bytes: 120_000_000_000, step: None, restarts: 0, route: None };
        let all = vec![
            State::Connect,
            State::Several { devices: vec![orchard_flow::Seen { device: d(), mode: UsbMode::Normal }, orchard_flow::Seen { device: Device { id: orchard_flow::DeviceId("b".into()), ..d() }, mode: UsbMode::Dfu }] },
            State::Unsupported { device: d(), not_for: None },
            State::Found { device: d(), mode: UsbMode::Normal, confirm_skip: false, restart: false },
            State::UsbAccessNeeded,
            State::Restarting { device: d(), slow: false },
            State::HelperInstalling { device: d() },
            State::HelperSignIn { device: d(), apple_id: Default::default(), password: Default::default(), problem: None, busy: false },
            State::HelperCode { device: d(), code: Default::default(), problem: None, busy: false },
            State::HelperInstallFailed { device: d(), reason: "no".into() },
            State::HelperSteps { device: d() },
            State::WaitingForIpados { device: d(), slow: false },
            State::ChooseSplit { device: d(), layout: layout(), omarchy_gb: 32, approved: false },
            State::Splitting { device: d(), omarchy_gb: 32, link: Link::Up, reopened: false, progress: None },
            State::SplitDone { device: d(), omarchy_gb: 32 },
            State::SplitInterrupted { device: d(), record: record.clone() },
            State::SplitStopped { device: d(), record },
            State::DfuAgain { device: d(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false },
            State::DownloadSteps { device: d() },
            State::WaitPwned { device: d(), why: Again::Install, failed: 0, left: false, restarting: false },
            State::EnteringKdfu { device: d(), why: Again::Install, left: false, problem: None },
            State::KdfuPassword { device: d(), why: Again::Install, password: Default::default(), problem: None },
            State::CreateAccount { device: d(), account: Account::default(), env: None, erase_approved: false, slow: false },
            State::ConfirmErase { device: d(), account: Account::default(), layout: layout(), approved: false },
            State::NotPrepared { device: d(), env: Some(layout()) },
            State::Installing { device: d(), percent: 3, link: Link::Up, streamed: false, step: None },
            State::InstallFailed { device: d() },
            State::Starting { device: d(), title: "Omarchy A".into() },
            State::Launching { device: d() },
            State::ChooseEntry { device: d(), entries: vec![orchard_flow::Entry { id: "a".into(), title: "Omarchy A".into(), kernel: "6.12".into(), default: true }], selected: 0 },
            State::NothingInstalled { device: d() },
            State::ChooseSystem { device: d(), mode: UsbMode::Normal, selected: 0, channel: Default::default() },
        ];
        for state in &all {
            match state {
                State::Connect | State::Several { .. } | State::Unsupported { .. } | State::Found { .. } | State::UsbAccessNeeded => {}
                State::Restarting { .. } | State::HelperInstalling { .. } | State::HelperSignIn { .. } | State::HelperCode { .. } | State::HelperInstallFailed { .. } | State::HelperSteps { .. } => {}
                State::WaitingForIpados { .. } | State::ChooseSplit { .. } | State::Splitting { .. } | State::SplitDone { .. } | State::SplitInterrupted { .. } | State::SplitStopped { .. } => {}
                State::DfuAgain { .. } | State::DownloadSteps { .. } | State::WaitPwned { .. } | State::EnteringKdfu { .. } | State::KdfuPassword { .. } => {}
                State::CreateAccount { .. } | State::ConfirmErase { .. } | State::NotPrepared { .. } | State::Installing { .. } | State::InstallFailed { .. } | State::Starting { .. } => {}
                State::Launching { .. } | State::ChooseEntry { .. } | State::NothingInstalled { .. } | State::ChooseSystem { .. } => {}
            }
        }
        all
    }

    #[test]
    fn every_state_has_a_step() {
        let states = every_state();
        let kinds: std::collections::HashSet<_> = states.iter().map(std::mem::discriminant).collect();
        assert_eq!(kinds.len(), states.len(), "each state once");
        for app in [App::Installer, App::Launcher] {
            for state in &states {
                let mut flow = flow(state.clone());
                if matches!(state, State::ChooseSystem { .. }) {
                    flow.systems = orchard_runtime::demo::systems().into_iter().map(|d| d.system).collect();
                    flow.asks_system = true;
                }
                let step = view(&flow, &program(app), &Local::default());
                // Something is on the screen for it: a question, a line
                // that turns, or the run's end.
                let shown = step.ask != Ask::Nothing || step.live.is_some() || step.end.is_some() || !step.send.is_empty();
                assert!(shown && !step.key.is_empty(), "{app:?} {state:?}: {step:?}");
            }
        }
    }

    #[test]
    fn a_guided_run_is_a_list_with_its_lit_row() {
        let run = Run { device: device(), phase: Phase::Hold };
        let state = State::DfuAgain { device: device(), why: Again::Install, seen: Some(UsbMode::Recovery), recovery: Some(run), again: false, awaits_start: false, by_hand: false, started: true };
        let step = view(&flow(state), &program(App::Installer), &Local { seconds: 2., ..Local::default() });
        let Ask::Steps { title, rows, at, done, .. } = &step.ask else { panic!("{step:?}") };
        assert_eq!((title.as_str(), rows.len(), *at), ("DFU mode", 5, Some(2)));
        assert!((*done - 0.5).abs() < 0.01, "{done}");
        assert_eq!(rows[2], Row { text: "Hold Home and Power".into(), secs: 4 });
    }

    #[test]
    fn a_held_device_ends_the_run() {
        let mut held = flow(State::Connect);
        held.lock_refused = Some("the device is in use by orchard load\nWait for it".into());
        let Some(End::Failed(e)) = view(&held, &program(App::Installer), &Local::default()).end else { panic!() };
        assert_eq!((e.code, e.message.as_str(), e.hint.as_deref()), (Code::Locked, "the device is in use by orchard load", Some("Wait for it")));
    }

    /// A file that couldn't be fetched ends nothing while no step waits
    /// for it. Where one does, it is said, with "Try again" and leaving;
    /// with nobody to answer it ends the run as it did.
    #[test]
    fn a_failed_download_is_said_where_a_step_waits_for_it() {
        let lost = orchard_flow::AssetState::Failed(orchard_flow::Cause::Network, "timed out".into());
        let mut ahead = flow(State::Connect);
        ahead.assets.set(Asset::RootImage, lost.clone());
        let shown = view(&ahead, &program(App::Installer), &Local::default());
        assert!(shown.end.is_none() && shown.id == StepId::Connect, "{shown:?}");
        let mut waited = flow(State::Installing { device: device(), percent: 0, link: orchard_flow::Link::Up, streamed: false, step: None });
        waited.assets.set(Asset::RootImage, lost);
        let shown = view(&waited, &program(App::Installer), &Local::default());
        let Ask::Pick { title, names, .. } = &shown.ask else { panic!("{shown:?}") };
        assert_eq!((title.clone(), names.as_slice()), ("A download didn't work".to_owned(), ["Try again".to_owned(), "Leave".to_owned()].as_slice()));
        let again = act(&waited, &program(App::Installer), &Local::default(), &shown, Answer::Row(0));
        assert_eq!((again.send, again.end.is_none()), (vec![Event::RetryAssets], true));
        for answer in [Answer::Row(1), Answer::Left] {
            let Some(End::Failed(e)) = act(&waited, &program(App::Installer), &Local::default(), &shown, answer).end else { panic!() };
            assert_eq!(e.code, Code::Network);
        }
        // The release is read with the root: a screen that waits for it says
        // so too, in place of "Reading the release" for good.
        let stick = orchard_flow::Device { whole_device: true, model: orchard_flow::Model::FireTvStick, ..device() };
        for state in [State::DownloadSteps { device: stick }, State::Found { device: device(), mode: UsbMode::Normal, confirm_skip: false, restart: false }] {
            let mut unread = flow(state);
            unread.release = None;
            unread.assets.set(Asset::RootImage, orchard_flow::AssetState::Failed(orchard_flow::Cause::Network, "timed out".into()));
            let shown = view(&unread, &program(App::Installer), &Local::default());
            assert_eq!(shown.id, StepId::FetchFailed, "{shown:?}");
            unread.release = flow(State::Connect).release;
            assert!(unread.release.is_some());
            let shown = view(&unread, &program(App::Installer), &Local::default());
            assert_ne!(shown.id, StepId::FetchFailed, "only the root is missing, and nothing here waits for it");
        }
        let mut unattended = program(App::Installer);
        unattended.answers.yes = true;
        let Some(End::Failed(e)) = view(&waited, &unattended, &Local::default()).end else { panic!() };
        assert_eq!(e.code, Code::Network);
    }
}

#[cfg(test)]
#[path = "flow_matrix.rs"]
mod flow_matrix;
