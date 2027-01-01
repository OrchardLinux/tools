//! A command for a person at the terminal, on one driver from its launch
//! to its end: the loop takes every flow that comes, draws the one step
//! [`super::flow_view`] makes of it, and sends the events of each answer.
//! It never waits for an answer: a question the flow makes moot ends, and
//! what is said meanwhile goes above the open one.
//!
//! Nothing here downloads, looks at USB or touches a device: that is the
//! driver's, started once the terminal is taken and stopped before it is
//! given back.
use super::account_step::{Ends, Form};
use super::flow_view::{self, act, view, Act, Answer, Ask, End, Live, Local, Program, Step, What};
use super::install::{self, Exit};
use super::prompts::{answer_rows, failed_rows, left_rows, numbered, spoken, Erase, Key, Line, List, Pick, PlaceAsk, Placed, Pump, Select, Steps, StorageAsk, Ui, Widget};
use super::term;
use orchard_cache::{Code, Error};
use orchard_flow::{Effect, Event, Flow, State};
use orchard_runtime::disk_file::Clash;
use orchard_runtime::driver::{self, Observer, Running};
use std::collections::{HashMap, HashSet};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Ctrl-C, counted: the loop sees it at its next look.
static PRESSES: AtomicUsize = AtomicUsize::new(0);
/// The drivers this process started (a run has one).
pub static STARTS: AtomicUsize = AtomicUsize::new(0);
const STOPPED: &str = "Stopped by Ctrl-C.";
/// How long a script's run looks at USB before it says nothing is there:
/// a device that was just connected takes a moment to say who it is.
const LOOKED: Duration = Duration::from_secs(4);
/// How long nothing may show before a run says what it waits for.
const LATE: Duration = Duration::from_millis(500);
/// How long the flow gets to leave the device as it should before a run
/// that was left or stopped ends.
const LEAVING: Duration = Duration::from_secs(2);

extern "C" fn on_interrupt(_signal: libc::c_int) {
    // The third one ends the run whatever the loop does.
    if PRESSES.fetch_add(1, Ordering::SeqCst) >= 2 {
        const SAID: &[u8] = b"\x1b[0m\x1b[?25h\n  Stopped by Ctrl-C.\n";
        term::restore_on_signal();
        let to = match term::TTY_FD.load(Ordering::SeqCst) {
            fd if fd >= 0 => fd,
            _ => 2,
        };
        // SAFETY: write and _exit are async-signal-safe.
        unsafe {
            libc::write(to, SAID.as_ptr().cast(), SAID.len());
            libc::_exit(130);
        }
    }
}

/// From here on Ctrl-C is the loop's: it tells the flow before the run ends.
pub fn catch_interrupts() {
    PRESSES.store(0, Ordering::SeqCst);
    // SAFETY: a handler of async-signal-safe calls only.
    unsafe {
        libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t);
    }
}

/// What the driver tells the loop.
pub struct Watch {
    flows: Sender<Flow>,
    /// The flow said the run is over.
    quit: Arc<AtomicBool>,
    /// Every effect, in order, for whoever wants to look (tests).
    effects: Option<Arc<Mutex<Vec<Effect>>>>,
}

impl Observer for Watch {
    fn await_ios<'a>(&self, state: &'a State) -> Option<&'a orchard_flow::Device> {
        install::returning_iphone(state)
    }
    fn changed(&mut self, flow: &Flow) {
        let _ = self.flows.send(flow.clone());
    }
    fn problem(&mut self, message: &str) {
        orchard_cache::note!("problem: {message}");
    }
    fn quit(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
    }
    // What the driver does and sees on USB, in the run log as the window
    // app's has it.
    fn effect(&mut self, effect: &Effect) {
        if let Some(effects) = &self.effects {
            effects.lock().unwrap_or_else(|e| e.into_inner()).push(effect.clone());
        }
        let said = match effect {
            // Not the account (it holds the password).
            Effect::StartInstall(_) => "StartInstall".to_owned(),
            effect => format!("{effect:?}"),
        };
        orchard_cache::note!("{} effect: {said}", orchard_runtime::install::stamp());
    }
    fn usb(&mut self, event: &Event) {
        orchard_cache::note!("{} usb: {event:?}", orchard_runtime::install::stamp());
    }
}

/// A run's one driver, and what comes from it.
pub struct Driven {
    pub running: Running,
    pub flows: Receiver<Flow>,
    quit: Arc<AtomicBool>,
}

/// Starts the run's driver; `effects`: where each of its effects is noted.
/// As [`start`], saying what it waits for once that takes: the board data
/// is read before the driver runs, and comes over the network where this
/// computer doesn't have it yet.
pub fn start_shown(ui: &Ui, options: driver::Options, demo: bool, effects: Option<Arc<Mutex<Vec<Effect>>>>) -> Result<Driven, Ended> {
    let (done, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || drop(done.send(start(options, demo, effects))));
    let since = Instant::now();
    loop {
        match started.recv_timeout(Duration::from_millis(50)) {
            Ok(driven) => return driven.map_err(|e| Ended::Failed(start_error(e, demo))),
            // Ctrl-C ends it here as anywhere: nothing runs yet to be told.
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if PRESSES.swap(0, Ordering::SeqCst) > 0 => {
                ui.stopped(STOPPED);
                return Err(Ended::Stopped);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if since.elapsed() >= LATE => ui.now("Reading the board data"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(Ended::Failed(Error::new(Code::Io, "the installer stopped"))),
        }
    }
}

pub fn start(options: driver::Options, demo: bool, effects: Option<Arc<Mutex<Vec<Effect>>>>) -> orchard_cache::Result<Driven> {
    let (flows, received) = std::sync::mpsc::channel();
    let quit = Arc::new(AtomicBool::new(false));
    let watch = Watch { flows, quit: quit.clone(), effects };
    STARTS.fetch_add(1, Ordering::SeqCst);
    let handle = if demo { driver::start_demo(options, watch) } else { driver::start(options, watch) }?;
    Ok(Driven { running: Running(handle), flows: received, quit })
}

/// The open question, whichever it is: one widget for the loop to ask
/// with. A key that leaves it open goes into `out`, which the loop takes
/// after each look.
struct Open<'a> {
    kind: Kind<'a>,
    title: String,
    out: Vec<Answer>,
    /// The flow moved on by itself: what stands as the answer.
    passed: Option<String>,
    /// The run ends here: the question stays as it stands.
    kept: bool,
    /// The person left by a key that leaves it open (the loop ends it).
    left: bool,
}

enum Kind<'a> {
    List(List),
    Select(Select),
    Pick(Pick),
    Erase(Erase),
    /// `tried`: the flow was seen trying what was sent.
    Line { line: Line<'static>, stays: bool, sent: bool, tried: bool },
    Form { form: Form, leaving: Option<Pick> },
    Place(PlaceAsk<'a>),
    Storage(StorageAsk<'a>),
    Steps { rows: Vec<flow_view::Row>, at: Option<usize>, done: f32, note: Option<String>, enter: bool, numbered: bool },
    Failed(String),
}

impl<'a> Open<'a> {
    /// None: nothing can be taken of what it offers.
    fn of(step: &'a Step, coloured: bool) -> Option<Open<'a>> {
        let (title, kind) = match &step.ask {
            Ask::Nothing => return None,
            Ask::List { title, rows, asks, on } => (title.clone(), Kind::List(List::new(title, rows)?.asking(asks).at(*on))),
            Ask::Select { title, rows, on } => (title.clone(), Kind::Select(Select::new(title, rows)?.at(*on))),
            Ask::Pick { title, told, names } => {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                (title.clone(), Kind::Pick(Pick::new(&[], title, told, &names)))
            }
            Ask::Erase { things, notes, above } => {
                let above = above.as_ref().map(|(title, answer)| answer_rows(title, answer)).unwrap_or_default();
                ("This erases".to_owned(), Kind::Erase(Erase::new(&above, things, notes)))
            }
            Ask::Line { title, secret, problem, stays, .. } => {
                let some = |typed: &str| if typed.trim().is_empty() { Err("Type it, or press Esc to leave".to_owned()) } else { Ok(()) };
                let mut line = if *secret { Line::secret(title, some) } else { Line::new(title, some) };
                if let Some(why) = problem {
                    line.refused(why);
                }
                (title.clone(), Kind::Line { line, stays: *stays, sent: false, tried: false })
            }
            Ask::Account { known, needs } => {
                let mut form = Form::new(known.clone());
                form.needs(needs.clone());
                ("Account".to_owned(), Kind::Form { form, leaving: None })
            }
            Ask::Place(place, false) => ("Storage".to_owned(), Kind::Place(PlaceAsk::new(place, coloured))),
            Ask::Place(place, true) => ("Storage".to_owned(), Kind::Place(PlaceAsk::new(place, coloured).erase_asked_after())),
            Ask::Storage { disk, from, approved } => {
                let known = move |going: &[String]| going.iter().all(|thing| approved.contains(thing));
                ("Storage".to_owned(), Kind::Storage(StorageAsk::new(disk, from.clone(), known, coloured)))
            }
            Ask::Steps { title, rows, at, done, note, enter, numbered } => (title.clone(), Kind::Steps { rows: rows.clone(), at: *at, done: *done, note: note.clone(), enter: *enter, numbered: *numbered }),
            Ask::Failed { why } => ("That didn't work".to_owned(), Kind::Failed(why.clone())),
        };
        Some(Open { kind, title, out: Vec::new(), passed: None, kept: false, left: false })
    }

    /// Takes over what the same question shows now; whether that changed.
    fn update(&mut self, step: &Step) -> bool {
        match (&mut self.kind, &step.ask) {
            (Kind::Steps { rows, at, done, note, enter, .. }, Ask::Steps { rows: r, at: a, done: d, note: n, enter: e, .. }) => {
                let changed = rows != r || at != a || (*done - *d).abs() > 0.004 || note != n || enter != e;
                if changed {
                    (*rows, *at, *done, *note, *enter) = (r.clone(), *a, *d, n.clone(), *e);
                }
                changed
            }
            (Kind::Form { form, .. }, Ask::Account { needs, .. }) => form.needs(needs.clone()),
            // Not taken: typed anew, with why.
            (Kind::Line { sent: true, tried, .. }, Ask::Line { busy: true, .. }) => {
                *tried = true;
                false
            }
            // Tried, and not taken.
            (Kind::Line { line, sent, tried, .. }, Ask::Line { problem: Some(why), busy: false, .. }) if *sent && *tried => {
                line.refused(why);
                (*sent, *tried) = (false, false);
                true
            }
            _ => false,
        }
    }
}

impl Widget for Open<'_> {
    type Answer = Answer;

    fn rows(&self, room: usize) -> Vec<String> {
        match &self.kind {
            Kind::List(list) => list.rows(room),
            Kind::Select(select) => select.rows(room),
            Kind::Pick(pick) => pick.rows(room),
            Kind::Erase(erase) => erase.rows(room),
            Kind::Line { line, .. } => line.rows(room),
            Kind::Form { leaving: Some(pick), .. } => pick.rows(room),
            Kind::Form { form, .. } => Widget::rows(form, room),
            Kind::Place(place) => place.rows(room),
            Kind::Storage(storage) => storage.rows(room),
            Kind::Steps { rows, at, done, note, numbered: plain, .. } => {
                let (rows, at, done, note, plain) = (rows.clone(), *at, *done, note.clone(), *plain);
                Steps::new(&self.title, move |room| match plain {
                    true => numbered(&rows.iter().map(|row| row.text.clone()).collect::<Vec<_>>(), room),
                    false => super::dfu_steps::list(&rows, at, done, note.as_deref(), room),
                })
                .rows(room)
            }
            Kind::Failed(why) => failed_rows(why, false, room),
        }
    }

    fn cursor(&self) -> Option<(usize, usize)> {
        match &self.kind {
            Kind::Erase(erase) => erase.cursor(),
            Kind::Place(place) => place.cursor(),
            Kind::Storage(storage) => storage.cursor(),
            _ => None,
        }
    }

    fn press(&mut self, key: Key) -> Option<Answer> {
        let row = |taken: Option<usize>| taken.map_or(Answer::Left, Answer::Row);
        match &mut self.kind {
            Kind::List(list) => {
                let before = list.on();
                let answer = list.press(key).map(row);
                if answer.is_none() && list.on() != before {
                    self.out.push(Answer::Moved(list.on()));
                }
                answer
            }
            Kind::Select(select) => {
                let before = select.on();
                let answer = select.press(key).map(row);
                if answer.is_none() && select.on() != before {
                    self.out.push(Answer::Moved(select.on()));
                }
                answer
            }
            Kind::Pick(pick) => pick.press(key).map(row),
            Kind::Erase(erase) => erase.press(key).map(|typed| if typed { Answer::Word } else { Answer::Left }),
            // Sent, it waits for what the flow makes of it.
            Kind::Line { sent: true, .. } => (key == Key::Leave).then_some(Answer::Left),
            Kind::Line { line, stays, sent, .. } => match line.press(key)? {
                Some(typed) if *stays => {
                    *sent = true;
                    self.out.push(Answer::Typed(typed));
                    None
                }
                Some(typed) => Some(Answer::Typed(typed)),
                None => Some(Answer::Left),
            },
            Kind::Form { form, leaving } => match leaving {
                Some(pick) => match pick.press(key)? {
                    Some(1) => Some(Answer::Left),
                    _ => {
                        *leaving = None;
                        None
                    }
                },
                None => match form.press(key)? {
                    Ends::Done => Some(Answer::Account(form.account())),
                    // Leaving gives up the start: asked once more.
                    Ends::Left => {
                        *leaving = Some(Pick::new(&[], "Leave without installing?", &[], &["Go back", "Leave"]));
                        None
                    }
                },
            },
            Kind::Place(place) => place.press(key).map(|placed| match placed {
                Placed::Install => Answer::Install,
                Placed::Resize => Answer::Resize,
                Placed::Erase => Answer::EraseAll,
                Placed::Disk => Answer::Disk,
                Placed::Leave => Answer::Left,
            }),
            Kind::Storage(storage) => storage.press(key).map(|marked| marked.map_or(Answer::Left, Answer::Marked)),
            Kind::Steps { enter, .. } => {
                match key {
                    Key::Enter if *enter => self.out.push(Answer::Enter),
                    Key::Leave => self.out.push(Answer::Left),
                    Key::Char(c) => self.out.push(Answer::Char(c)),
                    _ => {}
                }
                None
            }
            Kind::Failed(_) => match key {
                Key::Enter => Some(Answer::Enter),
                Key::Leave => Some(Answer::Left),
                _ => None,
            },
        }
    }

    fn gone(&mut self) -> Answer {
        Answer::Left
    }

    fn closed(&self, answer: Option<&Answer>, room: usize) -> Vec<String> {
        // The run ends over it: it stays as it stands.
        if self.kept {
            return self.rows(room);
        }
        let left = self.left || answer == Some(&Answer::Left);
        match (&self.kind, answer) {
            (Kind::List(list), Some(Answer::Row(i))) => list.closed(Some(&Some(*i)), room),
            (Kind::List(list), _) => list.closed(Some(&None).filter(|_| left), room),
            (Kind::Select(select), Some(Answer::Row(i))) => select.closed(Some(&Some(*i)), room),
            (Kind::Select(select), _) => select.closed(None, room),
            (Kind::Pick(_), _) => vec![],
            (Kind::Erase(erase), Some(Answer::Word)) => erase.closed(Some(&true), room),
            (Kind::Erase(_), _) => vec![],
            (Kind::Line { line, .. }, Some(Answer::Typed(typed))) => line.closed(Some(&Some(typed.clone())), room),
            // Taken by the flow, which went on.
            (Kind::Line { line, sent: true, .. }, None) if !left => line.closed(Some(&Some(String::new())), room),
            (Kind::Line { line, .. }, _) => line.closed(None, room),
            (Kind::Form { form, .. }, Some(Answer::Account(_))) => form.closed(Some(&Ends::Done), room),
            (Kind::Form { .. }, _) if left => left_rows("Account"),
            (Kind::Form { form, .. }, _) => form.over(false),
            (Kind::Place(place), Some(Answer::Install)) => place.closed(Some(&Placed::Install), room),
            (Kind::Place(place), Some(Answer::Resize)) => place.closed(Some(&Placed::Resize), room),
            (Kind::Place(place), Some(Answer::EraseAll)) => place.closed(Some(&Placed::Erase), room),
            (Kind::Place(place), Some(Answer::Disk)) => place.closed(Some(&Placed::Disk), room),
            (Kind::Place(place), _) => place.closed(None, room),
            (Kind::Storage(storage), Some(Answer::Marked(at))) => storage.closed(Some(&Some(at.clone())), room),
            (Kind::Storage(storage), _) => storage.closed(None, room),
            (Kind::Steps { .. }, _) => match &self.passed {
                Some(answer) if !left => {
                    orchard_cache::runlog::line("shown", &format!("{}: {answer}", self.title));
                    answer_rows(&self.title, answer)
                }
                _ if left => left_rows(&self.title),
                _ => vec![],
            },
            (Kind::Failed(why), _) => failed_rows(why, true, room),
        }
    }
}

/// How a run ended.
pub enum Ended {
    Done,
    Left,
    Failed(Error),
    Stopped,
    /// The command goes on by itself, with this way to make room.
    Route(orchard_flow::Helper),
}

impl Ended {
    pub fn exit(&self) -> ExitCode {
        ExitCode::from(self.status())
    }

    /// The exit status: one for each way a run ends, in every command.
    pub fn status(&self) -> u8 {
        match self {
            Ended::Done | Ended::Route(_) => Exit::Done as u8,
            Ended::Left => Exit::Interrupted as u8,
            Ended::Stopped => 130,
            Ended::Failed(e) => exit_of(e) as u8,
        }
    }
}

fn exit_of(e: &Error) -> Exit {
    match e.code {
        Code::InvalidInput => Exit::Usage,
        Code::NoDevice => Exit::NoDevice,
        Code::Unsupported => Exit::Unsupported,
        Code::NeedsInput => Exit::NeedsInput,
        Code::Network => Exit::Network,
        _ => Exit::Failed,
    }
}

/// The loop's own state: what it drew and sent, never what the device is.
pub struct Loop<'a> {
    ui: &'a Ui,
    program: &'a Program,
    events: Sender<Event>,
    flows: &'a Receiver<Flow>,
    quit: Arc<AtomicBool>,
    pub flow: Flow,
    local: Local,
    /// What was said once.
    said: HashSet<String>,
    /// The notices that stand now.
    noticed: HashSet<String>,
    /// The step whose events were sent without a key: once while it is
    /// the step, whatever it would send by now.
    sent: Option<String>,
    /// What the clock counts, and since when.
    clock: (Option<String>, Instant),
    /// Since when each thing that is timed runs.
    began: HashMap<String, Instant>,
    /// Since when the device is waited for (--wait).
    waits: Option<Instant>,
    wait: Option<Duration>,
    /// Ctrl-C was answered with the step's warning.
    warned: bool,
    /// The run ends: found while a question was open.
    ending: Option<Ended>,
    /// How a disk file's taken name is settled.
    clash: Option<Sender<Clash>>,
    /// The step that is voiced, and since when.
    since: (String, Instant),
    /// The answers given so far. Nothing is asked on a flow that hasn't
    /// heard the last of them yet ([`Event::Told`]).
    answers: u64,
}

impl<'a> Loop<'a> {
    pub fn new(ui: &'a Ui, program: &'a Program, driven: &'a Driven, wait: u64, clash: Option<Sender<Clash>>) -> Loop<'a> {
        Loop {
            ui,
            program,
            events: driven.running.events.clone(),
            flows: &driven.flows,
            quit: driven.quit.clone(),
            flow: Flow::new(),
            local: Local::default(),
            said: HashSet::new(),
            noticed: HashSet::new(),
            sent: None,
            clock: (None, Instant::now()),
            began: HashMap::new(),
            waits: None,
            wait: (wait > 0).then(|| Duration::from_secs(wait)),
            warned: false,
            ending: None,
            clash,
            answers: 0,
            since: (String::new(), Instant::now()),
        }
    }

    fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Whether the flow is still one from before the last answer: what it
    /// would ask now is the question just answered, or one for the choice
    /// before it. However long the driver takes: an answer the flow ignores
    /// is asked again once it was heard.
    fn settling(&self) -> bool {
        self.flow.told < self.answers
    }

    /// The next flow that came, taken as the loop's; false: none did.
    fn take(&mut self) -> bool {
        match self.flows.try_recv() {
            Ok(flow) => {
                self.local = flow_view::settle(&self.local, &flow);
                self.flow = flow;
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.ending.get_or_insert(Ended::Failed(Error::new(Code::Io, "the installer stopped")));
                false
            }
        }
    }

    /// Takes every flow that came and makes the step of the last; what
    /// each of them says is said.
    fn look(&mut self) -> Step {
        while self.take() {
            let step = self.step();
            self.voice(&step);
        }
        let step = self.step();
        self.voice(&step);
        step
    }

    /// As [`Loop::look`] while the question `key` is open: the flows are
    /// taken up to the first that makes another step, which is returned
    /// with nothing of it said yet (the open question ends first). Each
    /// step of the same question is given to `each` on the way.
    fn peek(&mut self, key: &str, each: &mut dyn FnMut(&Step)) -> Step {
        loop {
            let came = self.take();
            let step = self.step();
            if step.key != key || step.end.is_some() {
                return step;
            }
            self.voice(&step);
            each(&step);
            if !came {
                return step;
            }
        }
    }

    /// The step of the flow as it is.
    fn step(&mut self) -> Step {
        self.local.seconds = self.clock.1.elapsed().as_secs_f32();
        let mut step = view(&self.flow, self.program, &self.local);
        if step.clock != self.clock.0 {
            self.clock = (step.clock.clone(), Instant::now());
            self.local.seconds = 0.;
            if let Some(name) = &step.clock {
                self.began.entry(name.clone()).or_insert_with(Instant::now);
            }
            step = view(&self.flow, self.program, &self.local);
        }
        step
    }

    /// What `step` says is said, and what it sends is sent.
    fn voice(&mut self, step: &Step) {
        if let Some(local) = &step.local {
            self.local = Local { seconds: self.local.seconds, ..local.clone() };
        }
        for said in &step.said {
            if self.said.insert(said.key.clone()) {
                self.say(&said.what);
            }
        }
        let standing: HashSet<String> = step.notices.iter().map(|notice| notice.key.clone()).collect();
        for notice in &step.notices {
            if !self.noticed.contains(&notice.key) {
                self.say(&notice.what);
            }
        }
        self.noticed = standing;
        if self.sent.as_ref() != Some(&step.key) {
            for event in &step.send {
                self.send(event.clone());
            }
            self.sent = Some(step.key.clone());
        }
        if step.guard.is_none() {
            self.warned = false;
        }
        self.waits = match step.waits {
            true => self.waits.or(Some(Instant::now())),
            false => None,
        };
        if self.since.0 != step.key {
            self.since = (step.key.clone(), Instant::now());
        }
        // What turns is seen at least once, however short it stands; what
        // is usually there at once, only when it isn't.
        let shown = !step.late || self.since.1.elapsed() >= LATE;
        if step.ask == Ask::Nothing && step.end.is_none() && shown {
            self.live(step);
        }
    }

    fn say(&self, what: &What) {
        let timed = |text: &str, name: &str| match self.began.get(name) {
            Some(since) => format!("{text} in {}", spoken(since.elapsed())),
            None => text.to_owned(),
        };
        match what {
            What::Warn(text) => self.ui.warn(text),
            What::Answered(title, answer) => self.ui.answered(title, answer),
            What::Tell(text) => self.ui.tell(text),
            What::Steps(title, steps, note) => self.ui.steps(title, steps, note),
            What::Achieved(text) => self.ui.achieved(&timed(text, "installing")),
            What::Done(text, true) => self.ui.done(&timed(text, "splitting")),
            What::Done(text, false) => self.ui.done(text),
        }
    }

    fn live(&self, step: &Step) {
        match &step.live {
            Some(Live::Now(text)) => self.ui.now(text),
            Some(Live::At(text, part)) => self.ui.now_at(text, part),
            Some(Live::Percent(text, percent)) => self.ui.percent(text, *percent),
            Some(Live::Fetching(text, asset)) => self.ui.percent(text, orchard_runtime::exec::fetch_percent(*asset).into()),
            None => {}
        }
    }

    /// What an answer does; the end it leads to, if it ends the run.
    fn apply(&mut self, act: Act) -> Option<End> {
        if let Some(local) = act.local {
            self.local = local;
        }
        for said in &act.said {
            if self.said.insert(said.key.clone()) {
                self.say(&said.what);
            }
        }
        for event in act.send {
            self.send(event);
        }
        if let (Some(clash), Some(answers)) = (act.clash, &self.clash) {
            let _ = answers.send(clash);
        }
        act.end
    }

    /// Whether the device was waited for longer than --wait gives it.
    fn waited(&self) -> Option<Error> {
        // A script that gives no time to wait is told at once, as soon as
        // USB was looked at for long enough to know.
        if self.wait.is_none() && self.program.answers.script && self.since.0 == "connect" && self.since.1.elapsed() > LOOKED {
            return Some(Error::new(Code::NoDevice, "no iPhone or iPad is connected").hint("connect it by USB and run this again"));
        }
        let limit = self.wait.filter(|limit| self.waits.is_some_and(|since| since.elapsed() > *limit))?;
        Some(Error::new(Code::NoDevice, format!("the device wasn't there within {}", spoken(limit))).hint("Give --wait more seconds, or leave it out to wait without a limit."))
    }

    /// The flow gets a moment to leave the device as it should.
    fn leave_flow(&self) {
        self.send(Event::Quit);
        let since = Instant::now();
        while !self.quit.load(Ordering::SeqCst) && since.elapsed() < LEAVING {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ctrl-C at `step`: None where it only warned.
    fn interrupted(&mut self, step: &Step) -> Option<Ended> {
        let presses = PRESSES.swap(0, Ordering::SeqCst);
        let Some(guard) = &step.guard else {
            self.leave_flow();
            return Some(Ended::Stopped);
        };
        // Held until what runs has ended: nothing to warn of or to send.
        if guard.send.is_empty() && guard.fails.is_none() {
            return None;
        }
        if !self.warned && presses < 2 {
            self.warned = true;
            self.ui.warn(&guard.warns);
            return None;
        }
        if let Some(now) = &guard.now {
            self.ui.now(now);
        }
        for event in &guard.send {
            self.send(event.clone());
        }
        // What was asked of the device ends the run as the flow says it
        // went, however long that takes: the step shows it meanwhile.
        let Some(fails) = guard.fails.clone() else {
            // The line that was just put stands until the flow has it too.
            let (key, since) = (step.key.clone(), Instant::now());
            while since.elapsed() < Duration::from_secs(2) && flow_view::view(&self.flow, self.program, &self.local).key == key {
                if !self.take() {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            return None;
        };
        self.leave_flow();
        Some(Ended::Failed(fails))
    }

    fn end(&mut self, end: End) -> Ended {
        match end {
            End::Done(close) => {
                if let Some(text) = &close.warns {
                    self.ui.warn(text);
                }
                if let Some(path) = &close.serves {
                    return self.serve(path);
                }
                self.ui.close(&close.says, &close.commands.iter().map(|(what, run)| (*what, run.clone())).collect::<Vec<_>>(), &close.note);
                // The flow's own end.
                self.send(Event::Continue);
                Ended::Done
            }
            End::Left(line) => {
                self.leave_flow();
                self.ui.end(&line);
                Ended::Left
            }
            End::Reached(line) => {
                self.ui.end(&line);
                Ended::Done
            }
            // Outside the flow nothing is pretended: a demo never goes there.
            End::Route(_) if self.program.demo => {
                self.leave_flow();
                Ended::Failed(left_demo())
            }
            End::Route(helper) => Ended::Route(helper),
            End::Failed(error) => {
                self.leave_flow();
                Ended::Failed(error)
            }
        }
    }

    /// A system installed into a disk file runs from it: served until it
    /// shuts down.
    fn serve(&self, path: &str) -> Ended {
        let name = flow_view::Cx { flow: &self.flow, program: self.program, local: &self.local }.system();
        self.ui.answered("Disk file", path);
        // (Only while a file is served: a demo serves none.)
        let _awake = orchard_runtime::disk_file::serving().then(|| orchard_runtime::disk_file::Awake::hold("Serving a running system's disk (orchard install --disk)"));
        self.ui.now(&format!("{name} runs from this computer, keep this open until it shuts down"));
        PRESSES.store(0, Ordering::SeqCst);
        let mut warned = false;
        while orchard_runtime::disk_file::serving() {
            match PRESSES.load(Ordering::SeqCst) {
                0 => {}
                1 | 2 if !warned => {
                    warned = true;
                    self.ui.warn(&format!("Shut {name} down first. Ctrl-C twice more stops anyway, like pulling the power."));
                }
                1 | 2 => {}
                // The third: stopped under the running system.
                _ => return Ended::Failed(Error::new(Code::Refused, format!("{name} lost its disk while it ran"))),
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.ui.done(&format!("{name} shut down"));
        self.ui.end("Start it again with orchard launch --disk");
        Ended::Done
    }

    /// The whole run.
    pub fn run(&mut self) -> Ended {
        // Nothing is drawn of a flow that isn't the driver's yet.
        loop {
            match self.flows.recv_timeout(Duration::from_millis(50)) {
                Ok(flow) => break self.flow = flow,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if PRESSES.load(Ordering::SeqCst) > 0 => {
                    self.ui.stopped(STOPPED);
                    return Ended::Stopped;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ended::Failed(Error::new(Code::Io, "the installer stopped")),
            }
        }
        let mut next: Option<Step> = None;
        loop {
            let step = match next.take() {
                Some(step) => {
                    self.voice(&step);
                    step
                }
                None => self.look(),
            };
            // The step's own end first: the driver that ended behind its last
            // flow has said there why.
            if let Some(end) = step.end.clone() {
                self.ending = None;
                return self.end(end);
            }
            if let Some(ended) = self.ending.take() {
                return ended;
            }
            // A run that only makes room is over once the flow says so: the
            // device restarts into its own system.
            if self.program.ends == flow_view::EndsAt::Room && self.quit.load(Ordering::SeqCst) {
                let cx = flow_view::Cx { flow: &self.flow, program: self.program, local: &self.local };
                self.ui.end(&format!("Your {} is restarting into {}", cx.word(), cx.os()));
                return Ended::Done;
            }
            // Nobody is there to ask: what the flags leave open ends the run.
            if self.program.answers.script && step.ask != Ask::Nothing {
                // Several devices are no question for a script: it names one.
                if let State::Several { devices } = &self.flow.state {
                    let error = Error::new(Code::Ambiguous, format!("{} iPhones or iPads are connected", devices.len())).hint(orchard_device::select::NAME_ONE);
                    return self.end(End::Failed(error));
                }
                let what = match &step.ask {
                    Ask::Storage { .. } => format!("give the GB to free after {} with --size: nothing was changed", flow_view::Cx { flow: &self.flow, program: self.program, local: &self.local }.os()),
                    Ask::Erase { things, .. } => format!("{} would be erased: nothing was changed", things.join(", ")),
                    _ => "this needs a terminal: a question the options don't answer".to_owned(),
                };
                return self.end(End::Failed(Error::new(Code::InvalidInput, what)));
            }
            if PRESSES.load(Ordering::SeqCst) > 0 {
                match self.interrupted(&step) {
                    Some(ended) => {
                        if matches!(ended, Ended::Stopped) {
                            self.ui.stopped(STOPPED);
                        }
                        return ended;
                    }
                    None => continue,
                }
            }
            // A question waits until the flow has heard the last answer.
            // (A key pressed meanwhile is for no question, least of all for
            // the next one, which nobody has seen yet.)
            if step.ask != Ask::Nothing && self.settling() {
                let _ = self.ui.key(Duration::from_millis(10));
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let coloured = self.ui.coloured();
            let Some(mut open) = Open::of(&step, coloured) else {
                // Nothing is asked: the line turns (voiced), and the keys beside it.
                if let Some(error) = self.waited() {
                    return self.end(End::Failed(error));
                }
                let answer = match self.ui.key(Duration::from_millis(50)) {
                    Key::Char(c) => Some(Answer::Char(c)),
                    // Whatever is waited for can be left, but what a guard holds.
                    Key::Leave if step.guard.is_none() => Some(Answer::Left),
                    _ => None,
                };
                if let Some(answer) = answer {
                    let act = act(&self.flow, self.program, &self.local, &step, answer);
                    if let Some(end) = self.apply(act) {
                        return self.end(end);
                    }
                }
                continue;
            };
            let mut stopped = false;
            let mut ending: Option<End> = None;
            let ui = self.ui;
            // What turns before it, for the moment until it is drawn.
            self.live(&step);
            let answer = {
                let mut pump = |open: &mut Open<'_>| -> Pump {
                    // The keys that leave it open.
                    for answer in std::mem::take(&mut open.out) {
                        if let Answer::Typed(typed) = &answer {
                            orchard_cache::runlog::secret(typed);
                        }
                        let act = act(&self.flow, self.program, &self.local, &step, answer);
                        if let Some(end) = self.apply(act) {
                            open.left = matches!(end, End::Left(_));
                            ending = Some(end);
                            return Pump::Moot;
                        }
                    }
                    // Where something runs behind the question, Ctrl-C
                    // stops it, as in the approved build: the steps with
                    // the buttons (the device is taken somewhere), the
                    // account (the device starts meanwhile), and the
                    // install's own questions of system and storage, behind
                    // which its downloads run.
                    use flow_view::StepId::{Account, EraseOwn, Place, SkipConfirm, System, Wish};
                    let runs = matches!(step.ask, Ask::Steps { .. }) || matches!(step.id, System | Wish | EraseOwn | SkipConfirm | Place | Account);
                    if PRESSES.load(Ordering::SeqCst) > 0 && runs {
                        (open.kept, stopped) = (true, true);
                        return Pump::Moot;
                    }
                    // Ctrl-C at a question is leaving it, as Esc at its
                    // first screen does: nothing runs that it would stop.
                    if PRESSES.swap(0, Ordering::SeqCst) > 0 {
                        let cx = flow_view::Cx { flow: &self.flow, program: self.program, local: &self.local };
                        open.left = true;
                        ending = super::step_device::leave(&cx).end;
                        return Pump::Moot;
                    }
                    let mut changed = false;
                    let now = self.peek(&step.key, &mut |same| changed |= open.update(same));
                    if self.ending.is_some() {
                        return Pump::Moot;
                    }
                    if now.key != step.key || now.end.is_some() {
                        open.passed = flow_view::passed(&step, &self.flow);
                        next = Some(now);
                        return Pump::Moot;
                    }
                    if let Some(error) = self.waited() {
                        open.left = true;
                        self.leave_flow();
                        self.ending = Some(Ended::Failed(error));
                        return Pump::Moot;
                    }
                    if changed { Pump::Redraw } else { Pump::Idle }
                };
                ui.ask(&mut open, &mut pump)
            };
            drop(open);
            if let Some(end) = ending {
                return self.end(end);
            }
            if stopped {
                PRESSES.store(0, Ordering::SeqCst);
                self.leave_flow();
                self.ui.stopped(STOPPED);
                return Ended::Stopped;
            }
            if let Some(answer) = answer {
                if let Answer::Typed(typed) = &answer {
                    // Before anything is done with it: it reaches no log.
                    orchard_cache::runlog::secret(typed);
                }
                let act = act(&self.flow, self.program, &self.local, &step, answer);
                if let Some(end) = self.apply(act) {
                    return self.end(end);
                }
                // (Behind what was sent, and behind the rows that were lit
                // on the way to the answer, each of which was sent too.)
                self.answers += 1;
                self.send(Event::Told(self.answers));
            }
        }
    }
}

/// What was worked out before the terminal is taken over.
pub struct Given {
    /// The release index; empty for a system of orchard's list.
    pub index: String,
    /// The system was named, or its index was.
    pub named: Option<String>,
    pub asks_system: bool,
    pub password: Option<String>,
    pub pin: Option<String>,
    pub options: orchard_flow::Options,
    pub platform: Option<orchard_runtime::release::Platform>,
    /// The platform and boards a kernel built here is for.
    pub kernel: Option<(String, Vec<String>)>,
    pub tools: Option<(bool, orchard_runtime::release::Receipt)>,
}

/// A demo that would go on outside the flow, where nothing is pretended:
/// the device, USB and the downloads there are real.
pub fn left_demo() -> Error {
    Error::new(Code::Unsupported, "the demo doesn't play this way: it would go on with a real device")
}

/// A run that ends before its first step.
pub fn refused(args: &install::InstallArgs, e: Error) -> ExitCode {
    Ui::logged("orchard install", false, args.log.as_deref()).failed(&e);
    Ended::Failed(e).exit()
}

/// `orchard install` for a person at the terminal.
pub fn install(global: &crate::args::Global, args: &install::InstallArgs, given: &Given) -> ExitCode {
    let ui = Ui::logged("orchard install", false, args.log.as_deref());
    let ended = installing(&ui, global, args, given, None);
    if let Ended::Failed(error) = &ended {
        ui.failed(error);
    }
    ended.exit()
}

/// The run, from the driver's start to its end; `effects`: where the
/// driver's effects are noted.
pub fn installing(ui: &Ui, global: &crate::args::Global, args: &install::InstallArgs, given: &Given, effects: Option<Arc<Mutex<Vec<Effect>>>>) -> Ended {
    use orchard_flow::App;
    let fails = |code, message: String| Ended::Failed(Error::new(code, message));
    if args.demo.is_some() && !cfg!(debug_assertions) {
        return fails(Code::Unsupported, "the demo is only in development builds".into());
    }
    if let Err(why) = args.kdfu.apply() {
        return fails(Code::InvalidInput, why);
    }
    // --split is the consent to resize iOS on the 32-bit boards too.
    orchard_runtime::kloader::set_shrink_allowed(args.split.is_some());
    // The scripted device of the case, as the runtime's script plays it.
    #[cfg(debug_assertions)]
    if let Some(name) = args.demo.and_then(|case| clap::ValueEnum::to_possible_value(&case)) {
        orchard_runtime::demo::play(name.get_name());
    }
    let route = args.access_route();
    let chosen = match install::flow_options(route, args.boot_route(), &args.tool, args.orchard.as_ref(), args.busy_cpu, !args.kdfu.no_kloader) {
        Ok(chosen) => chosen,
        Err(why) => return fails(Code::Unsupported, why),
    };
    // How this program asks: each of these is the terminal's, not a choice.
    let options = orchard_flow::Options {
        // A file nothing waits for is fetched again without a word.
        quiet_fetches: true,
        wait_for_start: true,
        from_proxy: true,
        restart_linux: true,
        asks_linux_password: true,
        recommend_named: true,
        asks_passcode_history: true,
        settles_storage: true,
        leaves_recovery: true,
        reconnects: true,
        picks_device: true,
        ..chosen.unwrap_or_else(|| given.options.clone())
    };
    let secret = |path: &Option<std::path::PathBuf>| path.as_ref().map(install::read_secret).transpose().map(|read| read.filter(|text| !text.is_empty()));
    let apple_password = match secret(&args.apple_password_file) {
        Ok(password) => password,
        Err(why) => return fails(Code::InvalidInput, why),
    };
    let (clash, answers) = std::sync::mpsc::channel();
    let answers = Arc::new(Mutex::new(answers));
    let disk = args.disk.as_ref().map(|file| orchard_runtime::disk_file::DiskFile {
        file: file.clone(),
        clash: if args.replace { Clash::Replace } else if args.another { Clash::Another } else { Clash::Ask },
        answers: Some(answers.clone()),
    });
    // The Storage question's disk file: Orchard's own name for it, and a
    // name that is taken is asked about, as with --disk.
    let offer = orchard_runtime::disk_file::DiskFile { file: None, clash: Clash::Ask, answers: Some(answers) };
    let channel = args.channel.as_deref().and_then(orchard_flow::Channel::parse);
    let system = given.named.clone().map(|id| (id, channel));
    let mut driver = install::driver_options(App::Installer, global, Some(given.index.clone()), system, args.boot_route(), args.busy_cpu, args.m1n1.as_deref(), given.platform.clone(), given.tools.clone(), disk, options);
    driver.disk_offer = Some(offer);
    // The system is asked in the flow; one that was named, only its version.
    driver.asks_system = given.asks_system || given.named.is_some();
    if driver.channel.is_none() {
        driver.channel = channel;
    }
    let program = Program {
        app: App::Installer,
        answers: flow_view::Answers {
            yes: args.yes,
            channel: args.channel.clone(),
            split: args.split,
            no_split: args.no_split,
            remove_snapshot: args.remove_snapshot,
            access: route.and_then(install::access_helper),
            ios: args.ios.as_deref().and_then(install::ios_answer),
            apple_id: args.apple_id.clone(),
            apple_password,
            password: given.password.clone(),
            pin: given.pin.clone(),
            ssh: if args.ssh || args.usb_debugging { Some(true) } else if args.no_ssh { Some(false) } else { None },
            usb_debugging: args.usb_debugging,
            disk: args.disk.is_some(),
            // The scripted stick is the one named.
            board: global.device.board.clone().or_else(|| (args.demo == Some(crate::args::DemoInstall::Firetv)).then(|| "tank".to_owned())),
            kernel: given.kernel.clone(),
            entry: None,
            ..Default::default()
        },
        ends: Default::default(),
        demo: args.demo.is_some(),
        ready: orchard_runtime::ready::listen().as_secs(),
    };
    let demo = args.demo.is_some();
    // The one step before the driver: a Galaxy in Samsung's download mode
    // gets its loader (galaxy_step). A scripted run has no such phone.
    if !demo {
        match super::galaxy_step::first(ui, global, args) {
            Ok(()) => {}
            Err(e) if e.message == super::prompts::LEFT => {
                ui.end("Nothing was changed");
                return Ended::Left;
            }
            Err(e) => return Ended::Failed(e),
        }
    }
    catch_interrupts();
    let driven = match start_shown(ui, driver, demo, effects) {
        Ok(driven) => driven,
        Err(ended) => return ended,
    };
    let ended = Loop::new(ui, &program, &driven, args.wait, Some(clash)).run();
    // The driver ends before the terminal is given back: nothing of it
    // writes there afterwards.
    drop(driven);
    ended
}

/// The scripted device of a launch's case, set before its driver starts.
fn demo_launch(case: crate::args::DemoLaunch) {
    use crate::args::DemoLaunch::*;
    let set = |name: &str, value: &str| std::env::set_var(name, value);
    set("ORCHARD_DEMO_ENTRIES", match case {
        Start | Again | Missed | Retry => "1",
        Choose => "3",
        Nothing => "0",
    });
    match case {
        Again => set("ORCHARD_DEMO_RECOVERY", "again"),
        Missed => set("ORCHARD_DEMO_FAILS", "1"),
        Retry => set("ORCHARD_DEMO_START", "fails"),
        Start | Choose | Nothing => {}
    }
    // What an install in the same run finds: room beside its own system.
    set("ORCHARD_DEMO_ENV", "fresh");
}

/// `orchard launch` for a person at the terminal: the same loop on the
/// launcher's flow, and on the installer's from where "Install a system"
/// is chosen with nothing installed.
pub fn launch(global: &crate::args::Global, args: &install::LaunchArgs) -> ExitCode {
    use orchard_flow::App;
    let ui = Ui::logged("orchard launch", false, args.log.as_deref());
    let ended = (|| {
        let fails = |code, message: String| Ended::Failed(Error::new(code, message));
        if args.demo.is_some() && !cfg!(debug_assertions) {
            return fails(Code::Unsupported, "the demo is only in development builds".into());
        }
        if let Err(why) = args.kdfu.apply() {
            return fails(Code::InvalidInput, why);
        }
        if let Some(case) = args.demo {
            // A demo is on: nothing real is touched from here.
            #[cfg(debug_assertions)]
            orchard_runtime::demo::seal();
            demo_launch(case);
        }
        let boot = args.boot.as_deref().or(args.short.route());
        let chosen = match install::flow_options(None, boot, &args.tool, None, args.busy_cpu, !args.kdfu.no_kloader) {
            Ok(chosen) => chosen,
            Err(why) => return fails(Code::Unsupported, why),
        };
        // The terminal's ways of asking, and for an install in the same run.
        let options = orchard_flow::Options {
            // A file nothing waits for is fetched again without a word.
            quiet_fetches: true,
            // A device left in m1n1's proxy is restarted into its own
            // system when the run ends there, and one found there is
            // started from it.
            leaves_proxy: true,
            wait_for_start: true,
            restart_linux: install::restarts_linux(args),
            asks_linux_password: true,
            recommend_named: true,
            asks_passcode_history: true,
            settles_storage: true,
            leaves_recovery: true,
            reconnects: true,
            picks_device: true,
            ..chosen.unwrap_or_default()
        };
        let mut driver = install::driver_options(App::Launcher, global, args.index.as_deref().map(install::index_for), None, boot, args.busy_cpu, args.m1n1.as_deref(), None, None, None, options);
        // With nothing installed, the system to install is asked in the flow.
        driver.asks_system = args.index.is_none();
        let program = Program {
            app: App::Launcher,
            answers: flow_view::Answers { yes: args.yes, entry: args.entry.clone(), board: global.device.board.clone(), signs_in: args.demo.is_some() || signs_in(global), ..Default::default() },
            ends: Default::default(),
            demo: args.demo.is_some(),
            ready: orchard_runtime::ready::listen().as_secs(),
        };
        let demo = args.demo.is_some();
        catch_interrupts();
        let driven = match start_shown(&ui, driver, demo, None) {
            Ok(driven) => driven,
            Err(ended) => return ended,
        };
        // --entry starts the one it names, also where it is the only one.
        if args.entry.is_some() {
            let _ = driven.running.events.send(Event::AskEntry);
        }
        let ended = Loop::new(&ui, &program, &driven, args.wait, None).run();
        drop(driven);
        ended
    })();
    if let Ended::Failed(error) = &ended {
        ui.failed(error);
    }
    ended.exit()
}

/// Whether `orchard shell` reaches an installed system from this computer:
/// an install of its own left the user and made the key (what
/// orchard_remote asks for). Only looked at: nothing is made here.
fn signs_in(global: &crate::args::Global) -> bool {
    let Ok(store) = orchard_cache::store::Store::open(global.cache.as_deref()) else { return false };
    let ssh = store.dir().join("private/ssh");
    ssh.join("id_ed25519").is_file() && std::fs::read_to_string(ssh.join("user")).is_ok_and(|user| !user.trim().is_empty())
}

/// The scripted device of `dfu enter`'s case, set before its driver starts.
fn demo_dfu(case: crate::args::DemoDfu) {
    // A demo is on: nothing real is touched from here.
    #[cfg(debug_assertions)]
    orchard_runtime::demo::seal();
    use crate::args::DemoDfu::*;
    let set = |name: &str, value: &str| std::env::set_var(name, value);
    match case {
        Linux => set("ORCHARD_DEMO_MODE", "linux"),
        NoAnswer => {
            set("ORCHARD_DEMO_MODE", "linux");
            set("ORCHARD_DEMO_LINUX", "silent");
        }
        Again => {
            set("ORCHARD_DEMO_MODE", "linux");
            set("ORCHARD_DEMO_RECOVERY", "again");
        }
        Back => set("ORCHARD_DEMO_FAILS", "1"),
        // (=dropped, =replug stay: usbmuxd gave up on it, and it is
        // reconnected by software first.)
        Locked if std::env::var_os("ORCHARD_DEMO_LOCKED").is_none() => set("ORCHARD_DEMO_LOCKED", "1"),
        Ios | Locked => {}
    }
}

/// `orchard dfu enter` for a person at the terminal: the launcher's flow
/// up to DFU mode, where nothing is started.
pub fn dfu_enter(global: &crate::args::Global, wait: u64, demo: Option<crate::args::DemoDfu>) -> ExitCode {
    let ui = Ui::start("orchard dfu enter", false);
    let ended = (|| {
        if demo.is_some() && !cfg!(debug_assertions) {
            return Ended::Failed(Error::new(Code::Unsupported, "the demo is only in development builds"));
        }
        if let Some(case) = demo {
            demo_dfu(case);
        }
        into_dfu(&ui, global, wait, true, demo.is_some()).0
    })();
    if let Ended::Failed(error) = &ended {
        ui.failed(error);
    }
    ended.exit()
}

/// One run of `program` on the driver `options` describe, in `ui`: how it
/// ended, and the flow as it was then.
pub fn play(ui: &Ui, program: &Program, options: driver::Options, wait: u64) -> (Ended, Flow) {
    catch_interrupts();
    let driven = match start_shown(ui, options, program.demo, None) {
        Ok(driven) => driven,
        Err(ended) => return (ended, Flow::new()),
    };
    let mut run = Loop::new(ui, program, &driven, wait, None);
    let ended = run.run();
    let flow = run.flow.clone();
    drop(run);
    drop(driven);
    (ended, flow)
}

/// The launcher's flow up to DFU mode, where nothing is started, in a
/// frame that is there already; and the flow as it ended, which knows the
/// device. A jailbroken 32-bit one goes into kDFU from its own iOS, unless
/// `kloader` is off.
pub fn into_dfu(ui: &Ui, global: &crate::args::Global, wait: u64, kloader: bool, demo: bool) -> (Ended, Flow) {
    let options = orchard_flow::Options { stop_in_dfu: true, kloader, wait_for_start: true, restart_linux: true, asks_linux_password: true, leaves_recovery: true, reconnects: true, picks_device: true, quiet_fetches: true, ..Default::default() };
    let driver = install::driver_options(orchard_flow::App::Launcher, global, None, None, None, false, None, None, None, None, options);
    let program = Program { app: orchard_flow::App::Launcher, answers: flow_view::Answers::default(), ends: flow_view::EndsAt::Dfu, demo, ready: 0 };
    play(ui, &program, driver, wait)
}

/// Why the driver didn't start, in the words the steps have for it.
pub fn start_error(e: Error, demo: bool) -> Error {
    let listed = e.message.strip_prefix("orchard lists no system ").and_then(|rest| rest.strip_suffix(')')).and_then(|rest| rest.split_once(" (it lists "));
    if let Some((id, known)) = listed {
        return Error::new(Code::InvalidInput, format!("there is no system {id}")).hint(format!("There are: {known}"));
    }
    // "NAME has no CHANNEL channel".
    if let Some((name, channel)) = e.message.split_once(" has no ").and_then(|(name, rest)| Some((name, rest.strip_suffix(" channel")?))) {
        let error = Error::new(Code::InvalidInput, format!("{name} has no channel {channel}"));
        #[cfg(debug_assertions)]
        if demo {
            if let Some(found) = orchard_runtime::demo::systems().into_iter().find(|d| d.system.name == name) {
                let names: Vec<&str> = found.system.channels.iter().map(|offer| offer.channel.name()).collect();
                return error.hint(format!("It has: {}", names.join(", ")));
            }
        }
        let _ = demo;
        return error;
    }
    Error::new(e.code, format!("the installer couldn't start: {}", e.message))
}

#[cfg(test)]
mod tests {
    use super::super::prompts::tests::{asked, shows};
    use super::*;
    use orchard_flow::assets::Asset;
    use orchard_flow::App;

    /// The demo's script reads this process's environment and keeps what it
    /// did: one run of it at a time.
    pub(super) static ONE: Mutex<()> = Mutex::new(());

    /// The terminal's install as its flags leave it, on the scripted device.
    fn terminal() -> (Program, driver::Options) {
        program_of(App::Installer)
    }

    /// The terminal's program for `app`, on the scripted device.
    pub(super) fn program_of(app: App) -> (Program, driver::Options) {
        let program = Program { app, answers: flow_view::Answers::default(), ends: Default::default(), demo: true, ready: 0 };
        let mut options = driver::Options::new(app);
        options.asks_system = true;
        options.cache = std::env::temp_dir().join(format!("orchard-flow-loop-{}", std::process::id()));
        options.flow_options = orchard_flow::Options { wait_for_start: true, from_proxy: true, restart_linux: true, asks_linux_password: true, recommend_named: true, asks_passcode_history: true, settles_storage: true, leaves_recovery: true, picks_device: true, quiet_fetches: true, ..Default::default() };
        (program, options)
    }

    /// What a run did: its effects in order, what the terminal showed at
    /// its end, and how many drivers it started.
    pub(super) struct Played {
        pub effects: Vec<Effect>,
        pub shown: Vec<String>,
        pub starts: usize,
        /// The run came to its own end.
        pub done: bool,
    }

    /// Plays the demo's fresh install: each of `steps` waits until its text
    /// is on the screen (or, `effect:NAME`, until the driver did that),
    /// then types its keys or, `event:…`, lets the device do what the
    /// script has no case for. The run is stopped after the last one.
    fn plays(steps: &[(&str, &str)]) -> Played {
        plays_as(terminal(), &[], steps)
    }

    /// As [`plays`], for a program and the script's switches it runs with.
    pub(super) fn plays_as((program, options): (Program, driver::Options), script: &[(&str, &str)], steps: &[(&str, &str)]) -> Played {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("ORCHARD_DEMO_ENV", "fresh");
        for (name, value) in script {
            std::env::set_var(name, value);
        }
        let effects = Arc::new(Mutex::new(Vec::new()));
        let before = STARTS.load(Ordering::SeqCst);
        PRESSES.store(0, Ordering::SeqCst);
        let (ui, written, input) = asked();
        let driven = start(options, true, Some(effects.clone())).expect("the demo starts");
        let events = driven.running.events.clone();
        let steps: Vec<(String, String)> = steps.iter().map(|(wait, keys)| ((*wait).to_owned(), (*keys).to_owned())).collect();
        let (seen, done) = (effects.clone(), written.clone());
        let last = steps.last().map(|(wait, _)| wait.clone()).unwrap_or_default();
        let typist = std::thread::spawn(move || {
            for (wait, keys) in steps {
                let wait = wait.strip_prefix("end:").unwrap_or(&wait).to_owned();
                let since = Instant::now();
                let there = || match wait.strip_prefix("effect:") {
                    Some(name) => seen.lock().unwrap().iter().any(|effect| format!("{effect:?}").starts_with(name)),
                    None => done.shows().iter().any(|row| row.contains(&wait)),
                };
                while !there() {
                    if since.elapsed() > Duration::from_secs(45) {
                        PRESSES.store(1, Ordering::SeqCst);
                        return Err(format!("{wait:?} never came:\n{:#?}\n{:#?}", done.shows(), seen.lock().unwrap()));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                match keys.as_str() {
                    "event:start fails" => drop(events.send(Event::ChainFailed("it restarted normally instead".into()))),
                    keys => input.give(keys.as_bytes()),
                }
            }
            // Its last step is where the run is stopped (twice, for a step
            // that only warns at the first), unless that step is its end.
            if !last.starts_with("end:") {
                std::thread::sleep(Duration::from_millis(200));
                PRESSES.store(2, Ordering::SeqCst);
            }
            Ok(())
        });
            let ended = Loop::new(&ui, &program, &driven, 0, None).run();
        drop(driven);
        PRESSES.store(0, Ordering::SeqCst);
        if let Err(why) = typist.join().expect("the typist") {
            panic!("{why}");
        }
        let done = matches!(ended, Ended::Done);
        for (name, _) in script {
            std::env::remove_var(name);
        }
        let effects = effects.lock().unwrap().clone();
        Played { effects, shown: written.shows(), starts: STARTS.load(Ordering::SeqCst) - before, done }
    }

    fn at(effects: &[Effect], wanted: impl Fn(&Effect) -> bool) -> usize {
        effects.iter().position(wanted).unwrap_or_else(|| panic!("not among {effects:#?}"))
    }

    pub(super) const DOWN: &str = "\x1b[B";
    pub(super) const TO_DFU: [(&str, &str); 8] = [("◆  System", "\r"), ("◆  Version", "\r"), ("● Split the storage", DOWN), ("● Erase iPadOS", DOWN), ("● A disk file on this computer", DOWN), ("● Skip this step", "\r"), ("Skip this step?", DOWN), ("● Skip", "\r")];

    const ACCOUNT: [(&str, &str); 5] = [("◆  Password for the tablet user", "correct horse\r"), ("│  Repeat", "correct horse\r"), ("◆  Lock screen PIN", "123456\r"), ("│  Repeat", "123456\r"), ("◆  SSH", "\r")];

    /// `--demo=phone32`: the iPhone 5 in its own iOS is asked about the
    /// storage like every device, with the rows it can't take greyed and
    /// the first it can lit.
    #[test]
    fn the_32_bit_phone_is_asked_about_the_storage_with_its_rows_greyed() {
        let script = [("ORCHARD_DEMO_DEVICE", "n42"), ("ORCHARD_DEMO_KDFU", "1")];
        let steps: Vec<(&str, &str)> = [("◆  System", "\r"), ("◆  Version", "\r"), ("● kDFU", "\r"), ("● A disk file on this computer", DOWN), ("● Skip this step", "\r")].into_iter().chain(ACCOUNT).chain([("Enter install", "\r"), ("◆  Install Omarchy A?", "\r"), ("effect:StartInstall", "")]).collect();
        let played = plays_as(terminal(), &script, &steps);
        eprintln!("{}", played.shown.join("\n"));
        // Taken as it is: into kDFU from its iOS, and the install on the
        // storage as the install system read it.
        let kdfu = at(&played.effects, |e| matches!(e, Effect::EnterKdfu { .. }));
        assert!(at(&played.effects, |e| matches!(e, Effect::BootInstallEnv(_))) > kdfu);
        assert!(!played.effects.contains(&Effect::UseDiskFile), "{:#?}", played.effects);
        assert!(played.shown.iter().any(|row| row == "│  Skip this step"), "{:#?}", played.shown);
    }

    /// The question as the iPhone 5 has it: four rows, two greyed (on the
    /// test's terminal of 60 columns, which cuts the long hints).
    #[test]
    fn the_32_bit_phones_question_shows_every_row() {
        let script = [("ORCHARD_DEMO_DEVICE", "n42"), ("ORCHARD_DEMO_KDFU", "1")];
        let played = plays_as(terminal(), &script, &[("◆  System", "\r"), ("◆  Version", "\r"), ("● kDFU", "\r"), ("● A disk file on this computer", "")]);
        eprintln!("{}", played.shown.join("\n"));
        let from = played.shown.iter().position(|row| row == "◆  Storage").expect("the question");
        let rows: Vec<&str> = played.shown[from + 1..from + 5].iter().map(String::as_str).collect();
        assert_eq!(
            rows,
            [
                "│  · Split the storage              iOS gives up space for…",
                "│  · Erase iOS                      everything on it goes",
                "│  ● A disk file on this computer   iOS stays as it is",
                "│  ○ Skip this step                 only if this iPhone ha…",
            ]
        );
    }

    /// `--demo=retry-dfu`: the start fails and the device enumerates anew in
    /// the same DFU session. One start went out and no second one by
    /// itself; the question stays, and Try again starts once more.
    #[test]
    fn a_start_that_failed_in_dfu_mode_asks_and_starts_nothing_by_itself() {
        let script = [("ORCHARD_DEMO_START", "dfu")];
        let boots = |effects: &[Effect]| effects.iter().filter(|e| matches!(e, Effect::BootInstallEnv(_))).count();
        let to_start = || TO_DFU.into_iter().chain([("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r")]).chain(ACCOUNT);
        // Left at the question for three seconds: still one start.
        let steps: Vec<(&str, &str)> = to_start().chain([("◆  Starting your iPad didn't work", "")]).collect();
        let played = plays_as(terminal(), &script, &steps);
        assert_eq!(boots(&played.effects), 1, "{:#?}", played.effects);
        let steps: Vec<(&str, &str)> = to_start().chain([("◆  Starting your iPad didn't work", "\r"), ("◇  Starting your iPad didn't work", ""), ("end:Installed Omarchy A", "")]).collect();
        let played = plays_as(terminal(), &script, &steps);
        assert_eq!(boots(&played.effects), 2, "{:#?}", played.effects);
        assert_eq!(played.shown.iter().filter(|row| row.contains("didn't work")).count(), 1, "{:#?}", played.shown);
    }

    /// `--demo=devices`: two devices on USB, the second known three
    /// seconds after the first. Nothing is said or asked of the first
    /// meanwhile; then the one question, with both, and no warning.
    #[test]
    fn two_devices_are_asked_about_once_and_the_first_is_not_taken_meanwhile() {
        let script = [("ORCHARD_DEMO_SECOND", "1")];
        // Picked: the run is the iPad's, and the phone is never mentioned
        // on the way to the install by the patched iBSS.
        let steps: Vec<(&str, &str)> = [("Reading the connected devices", ""), ("◆  Device", DOWN), ("● iPad", "\r")].into_iter().chain(TO_DFU).chain([("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("effect:BootInstallEnv", "")]).collect();
        let played = plays_as(terminal(), &script, &steps);
        eprintln!("{}", played.shown.join("\n"));
        let shown = played.shown.join("\n");
        assert!(shown.contains("◇  Device\n│  iPad"), "{shown}");
        // Nothing was read or chosen for the phone before the question
        // (the iPad's system comes after its pick).
        assert!(!played.effects.iter().any(|e| matches!(e, Effect::ReadStorage(_))), "{:#?}", played.effects);
        for never in ["More than one device", "ipados", "linux", "iPhone 4s", "Unplug"] {
            assert!(!shown.contains(never), "{never}: {shown}");
        }
    }

    /// The stick's program: the board named, as `--demo=firetv` has it.
    fn stick() -> (Program, driver::Options) {
        let (mut program, options) = terminal();
        program.answers.board = Some("tank".into());
        (program, options)
    }

    /// `--demo=firetv`: the Fire TV Stick is asked about the storage like
    /// every device, before its case is opened; erasing is approved with
    /// the word only once the storage is read.
    #[test]
    fn the_stick_is_asked_about_the_storage_before_its_steps() {
        let script = [("ORCHARD_DEMO_DEVICE", "firetv")];
        let steps: Vec<(&str, &str)> = [("◆  System", "\r"), ("◆  Version", "\r"), ("● Erase Fire OS", "\r"), ("Put your Fire TV Stick in download mode", "")].into_iter().chain(ACCOUNT).chain([("Type erase to continue", "")]).collect();
        let played = plays_as(stick(), &script, &steps);
        eprintln!("{}", played.shown.join("\n"));
        let from = played.shown.iter().position(|row| row == "◇  Storage").expect("the question, answered");
        assert_eq!(played.shown[from + 1], "│  Erase Fire OS");
        // Nothing was approved by the row: the word is still asked, and
        // nothing is written before it.
        assert!(!played.effects.iter().any(|e| matches!(e, Effect::StartInstall(_) | Effect::UseDiskFile)), "{:#?}", played.effects);
    }

    /// The question as the stick has it, and the disk file taken there.
    #[test]
    fn the_stick_takes_a_disk_file_chosen_before_its_steps() {
        let script = [("ORCHARD_DEMO_DEVICE", "firetv")];
        let steps: Vec<(&str, &str)> = [("◆  System", "\r"), ("◆  Version", "\r"), ("● Erase Fire OS", DOWN), ("● A disk file on this computer", "\r"), ("Put your Fire TV Stick in download mode", "")].into_iter().chain(ACCOUNT).chain([("end:Installed Omarchy A", "")]).collect();
        let played = plays_as(stick(), &script, &steps);
        eprintln!("{}", played.shown.join("\n"));
        let disk = at(&played.effects, |e| *e == Effect::UseDiskFile);
        assert!(at(&played.effects, |e| matches!(e, Effect::BootInstallEnv(_))) > disk, "{:#?}", played.effects);
        assert!(!played.shown.iter().any(|row| row.contains("Type erase") || row.contains("This erases")), "{:#?}", played.shown);
        assert!(played.done);
    }

    /// `--demo=existing`: the bars of a running Linux have the disk file
    /// as a key, and it is the flow's event.
    #[test]
    fn the_bars_of_a_running_linux_take_the_disk_file_with_d() {
        let script = [("ORCHARD_DEMO_MODE", "linux"), ("ORCHARD_DEMO_ENV", "existing")];
        let played = plays_as(terminal(), &script, &[("◆  System", "\r"), ("◆  Version", "\r"), ("d disk file", "")]);
        eprintln!("{}", played.shown.join("\n"));
        let played = plays_as(terminal(), &script, &[("◆  System", "\r"), ("◆  Version", "\r"), ("d disk file", "d"), ("effect:UseDiskFile", "")]);
        eprintln!("{}", played.shown.join("\n"));
        assert!(played.shown.windows(2).any(|rows| rows[0] == "◇  Storage" && rows[1] == "│  A disk file on this computer"), "{:#?}", played.shown);
    }

    /// `--demo=unreadable`: the iPhone 4s whose install system can't read
    /// its storage. The same question comes back with only the disk file,
    /// the account isn't asked again, and the install goes into the file
    /// after one more start.
    #[test]
    fn a_storage_that_cant_be_read_leads_to_the_disk_file_in_the_same_run() {
        let script = [("ORCHARD_DEMO_DEVICE", "n94"), ("ORCHARD_DEMO_KDFU", "1"), ("ORCHARD_DEMO_MODE", "pwned"), ("ORCHARD_DEMO_STORAGE", "unreadable")];
        let steps: Vec<(&str, &str)> = [("◆  System", "\r"), ("◆  Version", "\r"), ("● A disk file on this computer", DOWN), ("● Skip this step", "\r")]
            .into_iter()
            .chain(ACCOUNT)
            .chain([("▲  Storage did not come up within 30 s", ""), ("· Skip this step", "\r"), ("end:Installed Omarchy A", "")])
            .collect();
        let played = plays_as(terminal(), &script, &steps);
        eprintln!("{}", played.shown.join("\n"));
        let effects = &played.effects;
        let disk = at(effects, |e| *e == Effect::UseDiskFile);
        assert!(matches!(effects[disk + 1], Effect::OpenInstall(_)), "{effects:#?}");
        // One start for the device's storage, one for the file; one driver.
        assert_eq!(effects.iter().filter(|e| matches!(e, Effect::BootInstallEnv(_))).count(), 2, "{effects:#?}");
        assert!(at(effects, |e| matches!(e, Effect::StartInstall(_))) > disk);
        assert_eq!(played.starts, 1);
        // The account was asked once, and nothing claims a write that failed.
        assert_eq!(played.shown.iter().filter(|row| row.contains("Password for the tablet user") || row.starts_with("◇  Account")).count(), 1, "{:#?}", played.shown);
        assert!(!played.shown.iter().any(|row| row.contains("went wrong") || row.contains("couldn't be installed")), "{:#?}", played.shown);
        assert!(played.done);
    }

    /// What a start needs is on its way before the person is asked for the
    /// buttons, and a system's root from the moment its row is lit.
    #[test]
    fn the_boards_files_come_before_the_first_dfu_step_and_the_root_with_the_lit_row() {
        let steps: Vec<(&str, &str)> = [("◆  System", DOWN), ("● Minimal Alpine", "\x1b[A"), ("● Omarchy A", "")].into_iter().chain(TO_DFU).chain([("◆  How to enter DFU mode", "\r"), ("1  Press Enter to start", "")]).collect();
        let played = plays(&steps);
        let effects = &played.effects;
        // The lit row: that system at once, and its root.
        let alpine = at(effects, |e| matches!(e, Effect::UseSystem(chosen) if chosen.id == "alpine"));
        assert!(matches!(effects[alpine + 1..].iter().find(|e| matches!(e, Effect::Fetch(_))), Some(Effect::Fetch(Asset::RootImage))), "{effects:#?}");
        let back = at(&effects[alpine..], |e| matches!(e, Effect::UseSystem(chosen) if chosen.id == "omarchy-a"));
        assert!(back > 0);
        // The way into DFU mode begins after everything the start waits for
        // was asked for.
        let dfu = at(effects, |e| matches!(e, Effect::EnterRecovery(_)));
        for asset in [Asset::PlatformLayer, Asset::Firmware, Asset::Chain, Asset::Palera1n, Asset::KernelPackage, Asset::RootImage] {
            assert!(at(effects, |e| *e == Effect::Fetch(asset)) < dfu, "{asset:?} after the way into DFU mode: {effects:#?}");
        }
        assert_eq!(played.starts, 1);
    }

    /// A start that fails is tried again in the same flow: no second driver,
    /// the account not asked twice, the downloads kept.
    #[test]
    fn the_driver_starts_once_also_when_a_start_is_tried_again() {
        let account = [("◆  Password for the tablet user", "correct horse\r"), ("│  Repeat", "correct horse\r"), ("◆  Lock screen PIN", "123456\r"), ("│  Repeat", "123456\r"), ("◆  SSH", "\r")];
        let steps: Vec<(&str, &str)> = TO_DFU
            .into_iter()
            .chain([("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("effect:BootInstallEnv", "event:start fails")])
            .chain(account)
            // The script's device comes up after all (it has no start that
            // fails for good): the same run goes on to the install.
            .chain([("● Try again", "\r"), ("│  Try again", "")])
            .collect();
        let played = plays(&steps);
        assert_eq!(played.starts, 1, "{:#?}", played.shown);
        let shown = played.shown.join("\n");
        assert!(shown.contains("◇  Starting your iPad didn't work\n│  Try again") && shown.matches("Password for the tablet user").count() == 1, "{shown}");
        // Nothing is fetched a second time for the second try.
        let fetched = |asset| played.effects.iter().filter(|e| **e == Effect::Fetch(asset)).count();
        assert_eq!((fetched(Asset::PlatformLayer), fetched(Asset::Chain)), (1, 1), "{:#?}", played.effects);
    }

    /// The files of the frontend, as they are compiled in.
    const FRONTEND: [(&str, &str); 11] = [
        ("flow_loop.rs", include_str!("flow_loop.rs")),
        ("flow_view.rs", include_str!("flow_view.rs")),
        ("step_account.rs", include_str!("step_account.rs")),
        ("step_device.rs", include_str!("step_device.rs")),
        ("step_dfu.rs", include_str!("step_dfu.rs")),
        ("step_end.rs", include_str!("step_end.rs")),
        ("step_found.rs", include_str!("step_found.rs")),
        ("step_helper.rs", include_str!("step_helper.rs")),
        ("step_start.rs", include_str!("step_start.rs")),
        ("step_storage.rs", include_str!("step_storage.rs")),
        ("step_system.rs", include_str!("step_system.rs")),
    ];

    /// A demo touches no USB, and neither does a real run from here: the
    /// frontend's files call nothing that lists USB, talks to a device or
    /// downloads. What a device needs is an effect of the flow, done by
    /// the driver, which a demo replaces whole.
    #[test]
    fn the_frontend_touches_no_usb_and_downloads_nothing() {
        // Split so that this list isn't found in this file itself.
        let reach = [["orchard", "_usb::"].concat(), ["usb", "mux::devices"].concat(), ["lock", "down::"].concat(), ["back_", "to_ios"].concat(), ["restart", "_at("].concat(), ["wait", "_gone("].concat(), ["download", "_ahead"].concat(), ["executor", "_for("].concat(), [".exec", "utor."].concat(), ["ramdisk", "_access::"].concat(), ["storage", "_now::"].concat()];
        for (name, text) in FRONTEND {
            for call in &reach {
                assert!(!text.contains(call.as_str()), "{name} reaches around the engine: {call}");
            }
        }
        // And the demo's driver is the script: a played run ends with the
        // device untouched (there is none), having done the flow's effects.
        let played = plays(&[("◆  System", "")]);
        assert!(played.effects.contains(&Effect::FetchSystems) && played.starts == 1, "{:#?}", played.effects);
    }

    /// In a process of its own on a terminal of its own (a pty): a demo
    /// install up to the steps into DFU mode, left there. The driver notes
    /// every effect and every USB event in the run log meanwhile; none of
    /// those lines is on the terminal, before the first frame or after the
    /// last.
    #[test]
    fn no_line_of_the_log_reaches_the_terminal() {
        const NAME: &str = "commands::flow_loop::tests::no_line_of_the_log_reaches_the_terminal";
        const ALONE: &str = "ORCHARD_TEST_FLOW_LOOP_LOG";
        if let Some(log) = std::env::var_os(ALONE) {
            // The switches of a test that ran beside this one's start.
            for (name, _) in std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("ORCHARD_DEMO_")) {
                std::env::remove_var(name);
            }
            std::env::set_var("ORCHARD_DEMO_ENV", "fresh");
            let (program, options) = terminal();
            let ui = Ui::on(term::Term::new(Some(std::path::Path::new(&log))), "orchard install");
            catch_interrupts();
            let driven = start(options, true, None).expect("the demo starts");
                    let ended = Loop::new(&ui, &program, &driven, 0, None).run();
            drop(driven);
            drop(ui);
            // What still runs of the driver writes after the terminal is back.
            orchard_cache::note!("a note after the last frame");
            std::thread::sleep(Duration::from_millis(150));
            assert!(matches!(ended, Ended::Left));
            return;
        }
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let log = std::env::temp_dir().join(format!("orchard-flow-loop-pty-{}.log", std::process::id()));
        let (mut terminal, mut its) = (0, 0);
        let mut size = libc::winsize { ws_row: 50, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: a new pty; both ends are owned below.
        assert_eq!(unsafe { libc::openpty(&mut terminal, &mut its, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) }, 0);
        let (terminal, its) = unsafe { (OwnedFd::from_raw_fd(terminal), OwnedFd::from_raw_fd(its)) };
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(ALONE, &log)
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .stdin(its.try_clone().unwrap())
            .stderr(its)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let steps: Vec<(&str, &str)> = TO_DFU.into_iter().chain([("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\x1b"), ("Nothing was changed", "")]).collect();
        let (mut bytes, mut step, since) = (Vec::new(), 0, Instant::now());
        let mut status = None;
        while status.is_none() && since.elapsed() < Duration::from_secs(40) {
            let mut fd = libc::pollfd { fd: terminal.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let mut read = [0u8; 4096];
            // SAFETY: poll and read on the pty this test owns.
            let n = unsafe {
                match libc::poll(&mut fd, 1, 20) {
                    1.. => libc::read(terminal.as_raw_fd(), read.as_mut_ptr().cast(), read.len()),
                    _ => 0,
                }
            };
            bytes.extend_from_slice(&read[..n.max(0) as usize]);
            if step < steps.len() && shows(&bytes).iter().any(|row| row.contains(steps[step].0)) {
                let keys = steps[step].1;
                // SAFETY: writes the keys to the pty.
                assert_eq!(unsafe { libc::write(terminal.as_raw_fd(), keys.as_ptr().cast(), keys.len()) }, keys.len() as isize);
                step += 1;
            }
            if n <= 0 {
                status = child.try_wait().unwrap();
            }
        }
        let _ = child.kill();
        let written = String::from_utf8_lossy(&bytes).into_owned();
        let logged = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(&log);
        let shown = shows(&bytes);
        assert!(status.is_some_and(|status| status.success()), "{status:?} at step {step}\n{shown:#?}\n{logged}");
        for line in ["effect:", "usb:", "a note after", "] ["] {
            assert!(!written.contains(line), "{line} is on the terminal:\n{shown:#?}");
        }
        // They were written, into the log.
        assert!(logged.contains("effect: FetchSystems") && logged.contains("effect: Fetch(PlatformLayer)") && logged.contains("a note after the last frame"), "{logged}");
        assert!(shown.iter().any(|row| row.contains("Nothing was changed")), "{shown:#?}");
    }
}

#[cfg(test)]
mod launch_tests {
    use super::tests::{plays_as, program_of, DOWN};
    use super::*;
    use orchard_flow::App;

    /// `orchard launch` with nothing installed: the same run goes on to
    /// install a system, on the one driver it started with.
    #[test]
    fn a_launch_with_nothing_installed_installs_in_the_same_run() {
        let steps = [("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("Nothing is installed on your iPad", "\r"), ("● Omarchy A", "")];
        let played = plays_as(program_of(App::Launcher), &[("ORCHARD_DEMO_ENTRIES", "0")], &steps);
        assert_eq!(played.starts, 1);
        let shown = played.shown.join("\n");
        assert!(shown.contains("◇  Nothing is installed on your iPad\n│  Install a system") && shown.contains("● Omarchy A"), "{shown}");
        // What is installed was asked for once, and nothing was started.
        let listed = played.effects.iter().filter(|e| matches!(e, Effect::ListEntries(_))).count();
        assert!(listed == 1 && !played.effects.iter().any(|e| matches!(e, Effect::BootEntry(_))), "{:#?}", played.effects);
    }
}

#[cfg(test)]
mod room_tests {
    use super::tests::{plays_as, program_of, DOWN, TO_DFU};
    use super::*;
    use orchard_flow::assets::Asset;
    use orchard_flow::App;

    const GB: u64 = 1_000_000_000;
    const UP: &str = "\x1b[A";
    const MISSED: &str = "That didn't work. Your iPad started iPadOS again.";

    /// `orchard dfu enter`'s program, on the scripted device.
    fn dfu_enter() -> (Program, driver::Options) {
        let (mut program, mut options) = program_of(App::Launcher);
        program.ends = flow_view::EndsAt::Dfu;
        options.flow_options = orchard_flow::Options { stop_in_dfu: true, wait_for_start: true, restart_linux: true, asks_linux_password: true, leaves_recovery: true, quiet_fetches: true, ..Default::default() };
        (program, options)
    }

    /// `orchard resize`'s program, on the scripted device.
    fn resize() -> (Program, driver::Options) {
        let (mut program, mut options) = program_of(App::Installer);
        program.ends = flow_view::EndsAt::Room;
        options.asks_system = false;
        options.flow_options = orchard_flow::Options { only_room: true, wait_for_start: true, restart_linux: true, asks_linux_password: true, recommend_named: true, asks_passcode_history: true, leaves_recovery: true, quiet_fetches: true, ..Default::default() };
        (program, options)
    }

    /// `orchard dfu enter`: the launcher's flow, ended in DFU mode with
    /// nothing asked of what is installed and nothing started.
    #[test]
    fn dfu_enter_ends_in_dfu_mode_and_starts_nothing() {
        let steps = [("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("end:iPad is in DFU mode", "")];
        let played = plays_as(dfu_enter(), &[], &steps);
        assert!(played.done && played.starts == 1, "{:#?}", played.shown);
        assert!(!played.effects.iter().any(|e| matches!(e, Effect::ListEntries(_) | Effect::BootEntry(_) | Effect::EnterRecovery(_))), "{:#?}", played.effects);
        let shown = played.shown.join("\n");
        assert!(shown.contains("◇  DFU mode\n│  Ready, let go of the buttons\n│\n└  iPad is in DFU mode"), "{shown}");
    }

    /// A driver that takes its time with every choice (2027-01-01: each took
    /// one to three seconds): a question that was answered is never asked
    /// again, struck out or answered for another system meanwhile.
    #[test]
    fn a_slow_driver_asks_nothing_twice() {
        let script = [("ORCHARD_DEMO_SECOND", "1"), ("ORCHARD_DEMO_SLOW", "2.4")];
        let steps = [("◆  Device", DOWN), ("● iPad", "\r"), ("◆  System", DOWN), ("● Minimal Alpine", UP), ("● Omarchy A", "\r"), ("◆  Version", "\r"), ("◆  Storage", "")];
        let played = plays_as(program_of(App::Installer), &script, &steps);
        let shown = played.shown.join("\n");
        eprintln!("{shown}");
        assert!(!shown.contains('■'), "{shown}");
        // The version is the lit one of the system that was taken.
        for (title, answer) in [("Device", "iPad"), ("System", "Omarchy A"), ("Version", "Stable")] {
            assert_eq!(played.shown.iter().filter(|row| row.ends_with(&format!("  {title}"))).count(), 1, "{title}: {shown}");
            assert!(shown.contains(&format!("◇  {title}\n│  {answer}")), "{title}: {shown}");
        }
    }

    /// The iPhone 5 in its own iOS beside another phone, startable from DFU
    /// mode and by kDFU.
    const BOTH_WAYS: [(&str, &str); 4] = [("ORCHARD_DEMO_DEVICE", "n42"), ("ORCHARD_DEMO_KDFU", "1"), ("ORCHARD_DEMO_FROM_DFU", "1"), ("ORCHARD_DEMO_SECOND", "1")];

    /// `dfu enter` as `run` and `launch --disk` have it: with the picker.
    fn guided(kloader: bool) -> (Program, driver::Options) {
        let (program, mut options) = dfu_enter();
        options.flow_options.picks_device = true;
        options.flow_options.kloader = kloader;
        (program, options)
    }

    /// Two phones: the one is picked, then how it starts, and DFU mode leads
    /// to the same question as on every device. kloader is not run.
    #[test]
    fn a_phone_with_both_ways_is_picked_and_then_asked_how_it_starts() {
        let steps = [("◆  Device", DOWN), ("● iPhone 5", "\r"), ("◆  How to start it", ""), ("● DFU mode", "\r"), ("◆  How to enter DFU mode", "\r"), ("effect:EnterRecovery", "")];
        let played = plays_as(guided(true), &BOTH_WAYS, &steps);
        let shown = played.shown.join("\n");
        eprintln!("{shown}");
        assert!(shown.contains("◇  Device\n│  iPhone 5"), "{shown}");
        assert!(shown.contains("◇  How to start it\n│  DFU mode\n│\n◇  How to enter DFU mode\n│  Through recovery"), "{shown}");
        assert!(!played.effects.iter().any(|e| matches!(e, Effect::EnterKdfu { .. })), "{:#?}", played.effects);
    }

    /// kDFU chosen: kloader runs, once asked.
    #[test]
    fn kdfu_chosen_goes_in_from_ios() {
        let steps = [("◆  Device", DOWN), ("● iPhone 5", "\r"), ("● DFU mode", DOWN), ("● kDFU", "\r"), ("effect:EnterKdfu", "")];
        let played = plays_as(guided(true), &BOTH_WAYS, &steps);
        let shown = played.shown.join("\n");
        assert_eq!(shown.matches("How to start it").count(), 1, "{shown}");
        assert!(!shown.contains("How to enter DFU mode") && !played.effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{shown}");
    }

    /// `--no-kloader` has answered it: straight to the way into DFU mode.
    #[test]
    fn no_kloader_answers_how_it_starts() {
        let steps = [("◆  Device", DOWN), ("● iPhone 5", "\r"), ("◆  How to enter DFU mode", "")];
        let shown = plays_as(guided(false), &BOTH_WAYS, &steps).shown.join("\n");
        assert!(!shown.contains("How to start it"), "{shown}");
    }

    /// With `--no-kloader` a kDFU phone that no tool of ours opens waits for
    /// the person's board, and the line says that, not kDFU.
    #[test]
    fn no_kloader_waits_for_the_board_not_for_kdfu() {
        let kdfu = [("ORCHARD_DEMO_DEVICE", "n42"), ("ORCHARD_DEMO_KDFU", "1")];
        let (program, mut options) = program_of(App::Launcher);
        options.flow_options.kloader = false;
        let shown = plays_as((program, options), &kdfu, &[("in pwned DFU mode with your board", "")]).shown.join("\n");
        assert!(!shown.contains("kDFU"), "{shown}");
    }

    /// A kDFU phone that no tool of ours opens is asked too, in every
    /// command: a board of the person's opens it from DFU mode. kDFU is lit,
    /// as Enter needs no board then; DFU mode waits for the board.
    #[test]
    fn a_phone_for_the_board_is_asked_with_kdfu_lit() {
        let kdfu = [("ORCHARD_DEMO_DEVICE", "n42"), ("ORCHARD_DEMO_KDFU", "1")];
        let install = || (program_of(App::Installer), &[("◆  System", "\r"), ("◆  Version", "\r")][..]);
        let launch = || (program_of(App::Launcher), &[][..]);
        let storage = &[("● A disk file on this computer", DOWN), ("● Skip this step", "\r")][..];
        for (name, (program, before), after) in [("run", (guided(true), &[][..]), &[][..]), ("install", install(), storage), ("launch", launch(), &[][..])] {
            let asked = [("◆  How to start it", ""), ("● kDFU", "\r")];
            let steps: Vec<(&str, &str)> = before.iter().copied().chain(asked).chain(after.iter().copied()).chain([("effect:EnterKdfu", "")]).collect();
            let played = plays_as(program, &kdfu, &steps);
            assert_eq!(played.shown.join("\n").matches("How to start it").count(), 1, "{name}: {:#?}", played.shown);
        }
        let storage = &[storage[0], storage[1], ("● Don't skip", DOWN), ("● Skip", "\r")][..];
        for (name, (program, before), after) in [("install", install(), storage), ("launch", launch(), &[][..])] {
            let asked = [("● kDFU", UP), ("● DFU mode", "\r")];
            let steps: Vec<(&str, &str)> = before.iter().copied().chain(asked).chain(after.iter().copied()).chain([("in pwned DFU mode with your board", "")]).collect();
            let played = plays_as(program, &kdfu, &steps);
            assert!(!played.effects.iter().any(|e| matches!(e, Effect::EnterKdfu { .. })), "{name}: {:#?}", played.effects);
        }
    }

    /// A device with one way is asked nothing: the iPad, whatever its boot
    /// route.
    #[test]
    fn one_way_is_no_question() {
        for start in [None, Some(orchard_flow::Start::Ibss), Some(orchard_flow::Start::Palera1n), Some(orchard_flow::Start::Checkra1n)] {
            let (program, mut options) = guided(true);
            options.flow_options.start = start;
            let played = plays_as((program, options), &[("ORCHARD_DEMO_FROM_DFU", "1")], &[("◆  How to enter DFU mode", "")]);
            assert!(!played.shown.join("\n").contains("How to start it"), "{start:?} {:#?}", played.shown);
        }
    }

    /// `--demo=missed` (`dfu enter --demo=back`): the buttons were missed
    /// and iPadOS started again. That is said once, and the way is asked
    /// again right under it, where it was taken last ("Buttons only"), with
    /// no Enter between; through recovery then restarts the device into
    /// recovery mode. Nothing was started. The install's round and the
    /// launcher's alike.
    #[test]
    fn a_missed_try_with_the_buttons_asks_the_way_again_where_it_was_taken() {
        let script = [("ORCHARD_DEMO_FAILS", "1"), ("ORCHARD_DEMO_ENTRIES", "1")];
        let round = [("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), (MISSED, ""), ("● Buttons only", UP), ("● Through recovery", "\r"), ("effect:EnterRecovery", "")];
        for (name, program, before) in [("install", program_of(App::Installer), &TO_DFU[..]), ("launch", program_of(App::Launcher), &[][..])] {
            let steps: Vec<(&str, &str)> = before.iter().copied().chain(round).collect();
            let played = plays_as(program, &script, &steps);
            let shown = played.shown.join("\n");
            eprintln!("{name}\n{shown}");
            assert_eq!(shown.matches("That didn't work").count(), 1, "{name}: {shown}");
            assert!(shown.contains(&format!("▲  {MISSED}\n│\n◇  How to enter DFU mode\n│  Through recovery")), "{name}: {shown}");
            let effects = &played.effects;
            assert_eq!(effects.iter().filter(|e| matches!(e, Effect::EnterRecovery(_))).count(), 1, "{name}: {effects:#?}");
            assert!(!effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_) | Effect::BootIpadosWithOverlay(_) | Effect::ListEntries(_))), "{name}: {effects:#?}");
        }
    }

    /// The other direction, in `orchard dfu enter`: the guided run through
    /// recovery mode missed. The question stands at "Through recovery";
    /// "Buttons only" then counts the buttons' steps, restarts nothing, and
    /// the run ends in DFU mode.
    #[test]
    fn a_missed_guided_try_asks_the_way_again_and_the_buttons_take_effect() {
        let steps = [("◆  How to enter DFU mode", "\r"), ("Press Enter to start", "\r"), (MISSED, ""), ("● Through recovery", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("end:iPad is in DFU mode", "")];
        let played = plays_as(dfu_enter(), &[("ORCHARD_DEMO_FAILS", "1")], &steps);
        let shown = played.shown.join("\n");
        eprintln!("{shown}");
        assert!(played.done, "{shown}");
        assert_eq!(shown.matches("That didn't work").count(), 1, "{shown}");
        assert!(shown.contains(&format!("▲  {MISSED}\n│\n◇  How to enter DFU mode\n│  Buttons only\n│\n◇  DFU mode\n│  Ready, let go of the buttons")), "{shown}");
        assert_eq!(played.effects.iter().filter(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartFromRecovery(_))).count(), 2, "{:#?}", played.effects);
    }

    /// `orchard resize --demo=retry`: the ramdisk's start fails, the device
    /// back in its own system. It is asked at once, once, by the name its
    /// running line had ("Starting the ramdisk", never "Starting iPadOS"),
    /// and stays until answered. Try again asks the way as ever, where it
    /// was taken last, and the next start is the second and the last.
    #[test]
    fn a_failed_start_of_the_ramdisk_is_asked_once_by_its_name_and_tried_again_once() {
        let failed = "Starting the ramdisk didn't work";
        let steps = [("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("◆  Starting the ramdisk didn't work", "\r"), ("◆  How to enter DFU mode", ""), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("Enter apply", "")];
        let played = plays_as(resize(), &[("ORCHARD_DEMO_START", "fails")], &steps);
        let shown = played.shown.join("\n");
        eprintln!("{shown}");
        assert_eq!(played.shown.iter().filter(|row| row.contains("didn't work")).count(), 1, "{shown}");
        assert!(shown.contains(&format!("◇  {failed}\n│  Try again\n│\n◇  How to enter DFU mode\n│  Buttons only")), "{shown}");
        assert!(!shown.contains("Starting iPadOS") && !shown.contains("restarted normally") && !shown.contains("time limit"), "{shown}");
        assert_eq!(played.effects.iter().filter(|e| matches!(e, Effect::BootIpadosWithOverlay(_))).count(), 2, "{:#?}", played.effects);
        assert!(!played.effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{:#?}", played.effects);
    }

    /// `orchard resize` by the ramdisk: the way is asked first, the size is
    /// the flow's in bytes, and the run ends with the device restarting;
    /// nothing of a system is fetched, and nothing installed.
    #[test]
    fn a_resize_makes_room_and_ends_there() {
        // (No way with an app is offered in a demo: those go on outside
        // the flow, for real.)
        let steps = [("◆  How to enter DFU mode", DOWN), ("● Buttons only", "\r"), ("1  Press Enter to start", "\r"), ("Enter apply", "64"), ("64 GB  −64 GB", "\r"), ("Resize iPadOS to 64 GB?", "\r"), ("end:restarting into iPadOS", "")];
        let played = plays_as(resize(), &[], &steps);
        assert!(played.done && played.starts == 1, "{:#?}", played.shown);
        let effects = &played.effects;
        assert!(effects.contains(&Effect::Resize { ipados_bytes: 64 * GB }) && effects.contains(&Effect::RestartIpad), "{effects:#?}");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Fetch(Asset::RootImage | Asset::PlatformLayer) | Effect::BootInstallEnv(_) | Effect::StartSplit { .. })), "{effects:#?}");
        let shown = played.shown.join("\n");
        assert!(!shown.contains("Access method") && shown.contains("◇  Storage\n│  iPadOS 128 GB → 64 GB\n") && shown.contains("└  Your iPad is restarting into iPadOS"), "{shown}");
    }
}

#[cfg(test)]
#[path = "flow_loop_fed.rs"]
mod fed;
