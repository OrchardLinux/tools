//! The way into DFU mode as one step of a command: the question which way,
//! then one list of what to do, the lit row counting down. The steps and
//! their times are the installers' (`orchard_flow::recovery`), and so is
//! what restarts the device in between (the launcher's flow).
use super::device_step::{brief, choose_device, system_on};
use super::install;
use super::prompts::{cells, ink, strong, Key, Ui, LEFT};
use super::term::{self, BLUE, GREEN, MUTED, SUB, TITLE, YELLOW};
use crate::args::{DemoDfu, DeviceArgs, Global};
use crate::output::{Output, Report};
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_flow::recovery::{self, Part, Phase, Run, Way};
use orchard_flow::{for_device, App, Device, Event, Flow, Sequence, State, UsbMode};
use orchard_remote::recovery::Restart;
use orchard_usb::Mode;
use serde::Serialize;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TITLE_TEXT: &str = "DFU mode";
const REACHED: &str = "Ready, let go of the buttons";
/// The cells of a row's countdown.
const COUNT: usize = 20;
/// How long the buttons alone may take beyond their steps.
const LATE: Duration = Duration::from_secs(6);
const RESTARTING: &str = "Restarting into recovery";
/// How long macOS's question may stay open once the device is there.
const HELD: Duration = Duration::from_secs(120);
/// How long a device may be off USB before it is asked for.
const GONE: Duration = Duration::from_secs(20);

/// A row: what to do, and for how many seconds (0: no time of its own).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    text: String,
    secs: u32,
}

fn rows(of: Vec<(Vec<Part>, Option<&'static str>)>) -> Vec<Row> {
    of.into_iter()
        .map(|(parts, time)| {
            let text: String = parts
                .into_iter()
                .map(|part| match part {
                    Part::Text(text) => for_device(&text.replace("this window", "this").replace(" together", "")).to_owned(),
                    Part::Button(name) => name.to_owned(),
                    Part::Start => "Press Enter to start".to_owned(),
                })
                .collect();
            Row { text, secs: time.map_or(0, |time| time.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)) }
        })
        .collect()
}

/// The buttons alone: the same list as the guided way, with a start and a
/// moment to get ready. Every row between them has a time to be lit for.
fn by_hand(sequence: Sequence) -> Vec<Row> {
    let steps = rows(recovery::by_hand_rows(sequence));
    if sequence == Sequence::Cable {
        return steps;
    }
    let last = steps.len() - 1;
    let start = [Row { text: "Press Enter to start".into(), secs: 0 }, Row { text: "Get ready".into(), secs: recovery::GET_READY.as_secs() as u32 }];
    start.into_iter().chain(steps.into_iter().enumerate().map(|(i, row)| Row { secs: if i < last { row.secs.max(3) } else { 0 }, ..row })).collect()
}

/// The list: row `at` is lit, `done` of its time over (0 to 1). Only
/// colours, the seconds and the bar change; a note has its own row below.
fn list(steps: &[Row], at: Option<usize>, done: f32, note: Option<&str>, room: usize) -> Vec<String> {
    let wide = steps.iter().map(|row| term::text_width(&row.text)).max().unwrap_or(0).min(room.saturating_sub(3));
    let mut shown: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let (lit, over) = (at == Some(i), at.is_some_and(|at| i < at));
            let mark = if over { ink(GREEN, "✓") } else { ink(if lit { BLUE } else { MUTED }, &(i + 1).to_string()) };
            let text = term::cut_end(&row.text, wide);
            let text = format!("{text}{}", " ".repeat(wide - term::text_width(&text)));
            let text = if lit { strong(TITLE, &text) } else { ink(if over { MUTED } else { SUB }, &text) };
            let mut line = format!("{mark}  {text}");
            // The number, the text, the seconds and the bar.
            let mut left = room.saturating_sub(3 + wide);
            if row.secs > 0 && !over && left >= 6 {
                let secs = if lit { (row.secs as f32 * (1. - done)).ceil() as u32 } else { row.secs };
                line += &format!("  {}", ink(if lit { TITLE } else { MUTED }, &format!("{secs:>2} s")));
                left -= 6;
                let bar = COUNT.min(left.saturating_sub(2));
                if lit && bar >= 5 {
                    line += &format!("  {}", cells((done * bar as f32) as usize, bar));
                }
            }
            line
        })
        .collect();
    if let Some(note) = note {
        shown.extend(term::wrap_spans(&[term::s(note, YELLOW)], room, 0).iter().map(|row| ink(YELLOW, &row.iter().map(|(text, _)| text.as_str()).collect::<String>())));
    }
    shown
}

/// The guided way's list `seconds` into its phase.
fn guided_list(run: &Run, seconds: f32, room: usize) -> Vec<String> {
    let steps = rows(recovery::rows(run.device.sequence));
    let at = match run.phase {
        Phase::Ready { .. } => Some(0),
        // It didn't come: nothing to hold, the note says so.
        Phase::Waiting => None,
        _ => run.row(),
    };
    let done = recovery::countdown(run, seconds).map_or(0., |(_, done)| done);
    let note = install::recovery_note(run).map(|(text, _)| text);
    list(&steps, at, done, note.as_deref(), room)
}

fn left() -> Error {
    Error::new(Code::Refused, LEFT)
}

/// Takes the device there with the person at the terminal; it is in DFU
/// mode when this returns. `global` names the one device it is about.
pub fn reach(ui: &Ui, global: &Global) -> Result<()> {
    let _watching = ui.watch(global.selector(None));
    go_there(ui, global)?;
    allowed(ui, global);
    Ok(())
}

/// Waits while macOS holds the device back: no program can open it before
/// Allow is clicked. Then says who else has it open: a browser takes it the
/// moment it is back, and the run may end before the watch looks again.
fn allowed(ui: &Ui, global: &Global) {
    let (selector, since) = (global.selector(None), Instant::now());
    while since.elapsed() < HELD && orchard_usb::list().unwrap_or_default().iter().any(|d| d.approval_pending && selector.matches(d)) {
        ui.allow_now();
        ui.now(super::prompts::ALLOWING);
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Some(device) = orchard_usb::list().unwrap_or_default().into_iter().find(|d| selector.matches(d)) {
        ui.used_by(orchard_runtime::using::program(&device.location).map(|(_, name)| name).as_deref(), true);
    }
}

fn go_there(ui: &Ui, global: &Global) -> Result<()> {
    let selector = global.selector(None);
    let there = orchard_usb::list().unwrap_or_default().into_iter().find(|d| selector.matches(d));
    let running = there.as_ref().is_some_and(|d| matches!(d.mode, Mode::Normal | Mode::Linux));
    if let Some(usb) = there.filter(|d| d.mode == Mode::Linux) {
        let catalog = Catalog::open(&global.data_dir()?)?;
        let board = orchard_runtime::board_of(&catalog, &usb).and_then(|name| catalog.board(&name).ok());
        if let Some(device) = board.map(|board| orchard_runtime::describe(&catalog, &board, "")) {
            orchard_flow::set_device_model(device.model);
            // The install system restarts for nobody: the buttons do it.
            if usb.system == Some(orchard_usb::System::Install) {
                return alone(ui, global, device.sequence, false);
            }
            let cache = orchard_cache::store::Store::open(global.cache.as_deref())?.dir().to_owned();
            let one = orchard_device::select::Selector { location: Some(usb.location.clone()), ..Default::default() };
            let reach = || Restart::reach(&cache, &one).map(|restart| Box::new(restart) as Box<dyn Admin>);
            return match from_linux(ui, &device, system_on(&usb), reach)? {
                Next::Buttons => alone(ui, global, device.sequence, false),
                Next::Recovery => {
                    if !install::wait_gone(&usb.location, Mode::Linux, Duration::from_secs(90)) {
                        ui.warn(&format!("{} didn't restart.", system_on(&usb)));
                        return alone(ui, global, device.sequence, false);
                    }
                    guided(ui, global, false, false)
                }
            };
        }
    }
    // Which device it is takes a moment to ask. The flow's own watch hears it
    // a look or two later, which held the question back for most of a second.
    let known = running.then(|| Catalog::open(&global.data_dir().ok()?).ok()).flatten().and_then(|catalog| super::device_step::known(global, &catalog));
    if let Some(device) = known {
        orchard_flow::set_device_model(device.model);
        if !through_recovery(ui, &device)? {
            return alone(ui, global, device.sequence, false);
        }
        ui.say_restore();
        ui.now(RESTARTING);
        return guided(ui, global, false, false);
    }
    // Not there yet (it restarts after a resize, or gets plugged in): asked
    // when it is.
    guided(ui, global, true, false)
}

/// A running system that can be restarted into recovery mode.
trait Admin {
    /// The user whose password it takes.
    fn user(&self) -> Option<String>;
    fn needs_password(&mut self) -> Result<bool>;
    /// False: not the password.
    fn unlock(&mut self, password: &str) -> Result<bool>;
    fn go(&mut self) -> Result<()>;
}

impl Admin for Restart {
    fn user(&self) -> Option<String> {
        Restart::user(self)
    }
    fn needs_password(&mut self) -> Result<bool> {
        Restart::needs_password(self)
    }
    fn unlock(&mut self, password: &str) -> Result<bool> {
        Restart::unlock(self, password)
    }
    fn go(&mut self) -> Result<()> {
        Restart::go(self)
    }
}

/// Where a running Linux goes on from.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// It restarts into recovery mode.
    Recovery,
    Buttons,
}

/// The installed system `name` that runs on `device`: restarted into
/// recovery mode, with its password where it wants one. Whatever keeps it
/// from that is said once, and the buttons do it.
fn from_linux(ui: &Ui, device: &Device, name: &str, reach: impl Fn() -> Result<Box<dyn Admin>>) -> Result<Next> {
    if !through_recovery(ui, device)? {
        return Ok(Next::Buttons);
    }
    let buttons = |why: &str| {
        ui.warn(why);
        Ok(Next::Buttons)
    };
    let mut admin = loop {
        ui.now(&format!("Reaching {name}"));
        match reach() {
            Ok(admin) => break admin,
            Err(e) => {
                ui.say(&format!("{name}: {e}"));
                if e.to_string().contains("Permission denied") {
                    return buttons(&format!("This computer can't sign in to {name}, so the buttons restart it."));
                }
                let ways = [("Try again".to_owned(), "unplug the cable, wait 5 seconds, plug it back in".to_owned()), ("Buttons only".to_owned(), "by hand".to_owned())];
                match ui.choose(&format!("{name} doesn't answer over USB"), &ways) {
                    Some(0) => {}
                    Some(_) => return Ok(Next::Buttons),
                    None => return Err(left()),
                }
            }
        }
    };
    let locked = match admin.needs_password() {
        Ok(locked) => locked,
        Err(e) => {
            ui.say(&format!("{name}: {e}"));
            return buttons(&format!("{name} doesn't let this computer restart it, so the buttons do."));
        }
    };
    let title = match admin.user() {
        Some(user) => format!("Password for {user} on {name}"),
        None => format!("Password on {name}"),
    };
    let admin = Rc::new(RefCell::new(admin));
    if locked {
        // Why the system refused altogether, whatever the password.
        let refused = Rc::new(RefCell::new(None));
        let (asked, no) = (admin.clone(), refused.clone());
        let given = ui.password(&title, move |typed| match asked.borrow_mut().unlock(typed) {
            Ok(true) => Ok(()),
            Ok(false) => Err("That's not the password".to_owned()),
            Err(e) => {
                *no.borrow_mut() = Some(e.to_string());
                Ok(())
            }
        });
        if given.is_none() {
            return Err(left());
        }
        let why = refused.borrow_mut().take();
        if let Some(why) = why {
            ui.say(&format!("{name}: {why}"));
            return buttons(&format!("{name} doesn't let this computer restart it, so the buttons do."));
        }
    }
    ui.say_restore();
    ui.now(RESTARTING);
    let went = admin.borrow_mut().go();
    match went {
        Ok(()) => Ok(Next::Recovery),
        Err(e) => {
            ui.say(&format!("{name}: {e}"));
            buttons(&format!("{name} couldn't restart into recovery, so the buttons do it."))
        }
    }
}

/// What `orchard dfu enter` ends with, for a script.
#[derive(Serialize)]
struct Entered {
    device: String,
    mode: &'static str,
}

impl Report for Entered {
    fn human(&self) -> Vec<u8> {
        // Said on the terminal already.
        Vec::new()
    }
}

/// `orchard dfu enter` for a person at the terminal: the device, then the
/// way into DFU mode; nothing is started there. None: an old iPhone or iPad
/// that its own jailbreak takes to kDFU, which the launcher's way does.
pub fn enter(global: &Global, wait: u64, demo: Option<DemoDfu>) -> Result<Option<Output>> {
    let ui = Ui::start("orchard dfu enter", global.json);
    let name = match demo {
        Some(case) => pretend(&ui, global, case).map(Some),
        None => entered(&ui, global, wait),
    }
    .inspect_err(|e| ui.failed(e))?;
    let Some(name) = name else { return Ok(None) };
    ui.end(&format!("{name} is in DFU mode"));
    Ok(Some(Entered { device: name, mode: "dfu" }.into()))
}

fn entered(ui: &Ui, global: &Global, wait: u64) -> Result<Option<String>> {
    let catalog = Catalog::open(&global.data_dir()?)?;
    let found = choose_device(global, &catalog, wait, ui)?;
    let name = brief(&found.name()).to_owned();
    if found.usb.mode == Mode::Normal && found.device.as_ref().is_some_and(|d| d.routes.kdfu) {
        return Ok(None);
    }
    let mut only = global.clone();
    only.device = DeviceArgs { location: Some(found.usb.location.clone()), ..Default::default() };
    if found.usb.mode == Mode::Dfu {
        ui.say_restore();
        allowed(ui, &only);
    } else {
        if let Some(device) = &found.device {
            orchard_flow::set_device_model(device.model);
        }
        reach(ui, &only)?;
    }
    Ok(Some(name))
}

/// The stand-in for a system that wants a password, for the demo.
struct Pretend;

impl Admin for Pretend {
    fn user(&self) -> Option<String> {
        Some("tablet".into())
    }
    fn needs_password(&mut self) -> Result<bool> {
        Ok(true)
    }
    fn unlock(&mut self, password: &str) -> Result<bool> {
        std::thread::sleep(Duration::from_millis(400));
        Ok(password != "wrong")
    }
    fn go(&mut self) -> Result<()> {
        std::thread::sleep(Duration::from_secs(2));
        Ok(())
    }
}

/// The whole way with scripted devices; nothing on USB is looked at.
fn pretend(ui: &Ui, global: &Global, case: DemoDfu) -> Result<String> {
    let device = orchard_runtime::demo::device();
    orchard_flow::set_device_model(device.model);
    let name = brief(&device.name).to_owned();
    if case == DemoDfu::Locked {
        super::device_step::ask_to_unlock(ui, Some(orchard_flow::device_word()));
        std::thread::sleep(Duration::from_secs(4));
    }
    let runs = if matches!(case, DemoDfu::Ios | DemoDfu::Back | DemoDfu::Locked) { "iPadOS 16.5" } else { "Debian" };
    ui.answered("Device", &format!("{name} · {runs}"));
    pretend_way(ui, global, &device, case).map(|()| name)
}

/// The scripted way into DFU mode alone, for a command that goes on there.
pub fn pretend_way(ui: &Ui, global: &Global, device: &Device, case: DemoDfu) -> Result<()> {
    if matches!(case, DemoDfu::Ios | DemoDfu::Back | DemoDfu::Locked) {
        if case == DemoDfu::Back {
            std::env::set_var("ORCHARD_DEMO_FAILS", "1");
        }
        return guided(ui, global, true, true);
    }
    let silent = std::cell::Cell::new(case == DemoDfu::NoAnswer);
    let next = from_linux(ui, device, "Debian", || {
        std::thread::sleep(Duration::from_millis(1500));
        match silent.replace(false) {
            true => Err(Error::new(Code::Timeout, "the device is on USB, but SSH to it did not get in")),
            false => Ok(Box::new(Pretend) as Box<dyn Admin>),
        }
    })?;
    match next {
        Next::Buttons => alone(ui, global, device.sequence, true)?,
        Next::Recovery => {
            // The scripted device is found in recovery mode.
            std::env::set_var("ORCHARD_DEMO_RECOVERY", if case == DemoDfu::Again { "again" } else { "1" });
            guided(ui, global, false, true)?;
        }
    }
    Ok(())
}

/// The scripted device after a resize: it restarts into its system.
pub fn pretend_restarted(ui: &Ui, global: &Global) -> Result<()> {
    ui.now(for_device("Waiting for your iPad"));
    std::thread::sleep(Duration::from_secs(3));
    guided(ui, global, true, true)
}

/// The scripted buttons alone, as from the install system.
pub fn pretend_buttons(ui: &Ui, global: &Global, device: &Device) -> Result<()> {
    alone(ui, global, device.sequence, true)
}

/// Which way, asked where there are two: a device that runs its system and
/// has buttons to hold.
fn through_recovery(ui: &Ui, device: &Device) -> Result<bool> {
    match recovery::way(device.sequence) {
        // Its remote's own steps restart it, and it has no recovery screen.
        Way::Remote => Ok(false),
        Way::Cable => Ok(true),
        Way::Buttons if ui.yes() => {
            ui.answered("How to enter DFU mode", "Through recovery");
            Ok(true)
        }
        Way::Buttons => {
            let ways = [(format!("Through recovery{}", super::prompts::RECOMMENDED), "guided".to_owned()), ("Buttons only".to_owned(), "by hand".to_owned())];
            ui.choose("How to enter DFU mode", &ways).map(|way| way == 0).ok_or_else(left)
        }
    }
}

/// Whether the device is in DFU mode, looked for beside the countdown.
struct Watch {
    there: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

impl Watch {
    fn start(global: &Global) -> Watch {
        let watch = Watch { there: Default::default(), over: Default::default() };
        let (global, there, over) = (global.clone(), watch.there.clone(), watch.over.clone());
        std::thread::spawn(move || {
            while !over.load(Ordering::SeqCst) {
                if super::run::find_in(&global, Duration::ZERO, true).is_ok() {
                    there.store(true, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        watch
    }

    fn there(&self) -> bool {
        self.there.load(Ordering::SeqCst)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
    }
}

/// The buttons alone, straight from the running system.
fn alone(ui: &Ui, global: &Global, sequence: Sequence, demo: bool) -> Result<()> {
    ui.say_restore();
    let steps = by_hand(sequence);
    let watch = if demo { Watch { there: Default::default(), over: Default::default() } } else { Watch::start(global) };
    // A try failed: the next one waits in a step of its own.
    let mut failed = false;
    let why = for_device("Your iPad isn't in DFU mode.");
    term::forget_typed();
    // The power cord's steps have nothing to start.
    let waits = sequence == Sequence::Cable;
    let began = Instant::now();
    loop {
        match failed {
            true => ui.didnt_work(why, false),
            false => ui.step(TITLE_TEXT, |room| list(&steps, (!waits).then_some(0), 0., None, room)),
        }
        while !watch.there() {
            if let Err(e) = ui.waited(began) {
                ui.step_over(TITLE_TEXT, None);
                return Err(e);
            }
            match ui.key(Duration::from_millis(100)) {
                Key::Enter if !waits => break,
                Key::Leave => {
                    ui.step_over(TITLE_TEXT, None);
                    return Err(left());
                }
                _ => {}
            }
        }
        if failed {
            ui.didnt_work(why, true);
        }
        for (i, row) in steps.iter().enumerate().skip(1) {
            let since = Instant::now();
            let last = i + 1 == steps.len();
            let time = if last { LATE } else { Duration::from_secs(row.secs.into()) };
            while !watch.there() && since.elapsed() < time {
                let done = if last { 0. } else { since.elapsed().as_secs_f32() / time.as_secs_f32() };
                ui.step(TITLE_TEXT, |room| list(&steps, Some(i), done, None, room));
                // The scripted device comes a moment after its last step.
                if demo && last && since.elapsed() > Duration::from_secs(1) {
                    watch.there.store(true, Ordering::SeqCst);
                }
                if ui.key(Duration::from_millis(50)) == Key::Leave {
                    ui.step_over(TITLE_TEXT, None);
                    return Err(left());
                }
            }
        }
        if watch.there() {
            ui.step_over(TITLE_TEXT, Some(if waits { "Ready" } else { REACHED }));
            return Ok(());
        }
        // Pressed on the way: no answer to what comes now.
        term::forget_typed();
        failed = true;
    }
}

/// Through recovery mode: the flow restarts the device, twice, and says
/// which row is lit. `ask`: the way wasn't chosen yet, so a device that runs
/// its system is restarted only after the question. `demo`: with the scripted
/// stand-in for a device.
fn guided(ui: &Ui, global: &Global, mut ask: bool, demo: bool) -> Result<()> {
    let options = orchard_flow::Options { stop_in_dfu: true, wait_for_start: true, ..Default::default() };
    let (handle, flows) = install::start(App::Launcher, global, None, None, None, false, None, None, None, None, demo, options).map_err(|e| Error::new(Code::Io, format!("couldn't look for the device: {e}")))?;
    // Ends with this step: what comes next has the device to itself.
    let handle = orchard_runtime::driver::Running(handle);
    let send = |event: Event| {
        let _ = handle.events.send(event);
    };
    let mut run: Option<(Run, Instant)> = None;
    let mut buttons = true;
    // Said once: a locked device, one only the person restarts.
    let (mut locked, mut stuck) = (false, false);
    let mut away: Option<Instant> = None;
    // The round's start was approved by the choice of the way.
    let mut started = false;
    // Whether the next restart into recovery is approved: by the choice of the
    // way, once. After a try each one waits for Enter; `back`: it does now,
    // and whether that is at the round's start.
    let mut go = true;
    let mut back: Option<bool> = None;
    let mut why = String::new();
    // The state answered last: each is answered once, or a second Continue
    // would start the countdown.
    let mut last = None;
    let began = Instant::now();
    loop {
        // Not while the buttons are held.
        if run.as_ref().is_none_or(|(run, _)| matches!(run.phase, Phase::Ready { .. })) {
            if let Err(e) = ui.waited(began) {
                if run.is_some() {
                    ui.step_over(TITLE_TEXT, None);
                }
                return Err(e);
            }
        }
        if let Some((run, since)) = &run {
            ui.step(TITLE_TEXT, |room| guided_list(run, since.elapsed().as_secs_f32(), room));
            match ui.key(Duration::ZERO) {
                Key::Enter if matches!(run.phase, Phase::Ready { .. }) => send(Event::Continue),
                Key::Leave if matches!(run.phase, Phase::Ready { .. }) => {
                    ui.step_over(TITLE_TEXT, None);
                    install::back_to_ios(global, &run.device.id.0);
                    return Err(left());
                }
                Key::Leave if run.stoppable() => send(Event::Cancel),
                _ => {}
            }
        } else if let Some(at_start) = back {
            match ui.key(Duration::ZERO) {
                Key::Enter => {
                    (go, back, started) = (true, None, at_start);
                    ui.didnt_work(&why, true);
                    ui.now(RESTARTING);
                    send(Event::Continue);
                }
                Key::Leave => {
                    ui.didnt_work(&why, true);
                    return Err(left());
                }
                _ => {}
            }
        } else if away.is_some_and(|since| since.elapsed() > GONE) {
            ui.now(for_device("Connect your iPad by USB"));
        }
        let flow: Flow = match flows.recv_timeout(Duration::from_millis(50)) {
            Ok(flow) => flow,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err(Error::new(Code::Io, "the watch over the device stopped")),
        };
        // The scripted device has nobody else on USB to look for.
        if demo {
            ui.used_by(flow.used_by.as_ref().map(|(_, name)| name.as_str()), flow.at.is_some());
        }
        if let Some((said, why, ..)) = install::failed_asset(&flow) {
            return Err(Error::new(Code::Io, said).hint(why));
        }
        if let Some(refusal) = &flow.lock_refused {
            let (said, hint) = refusal.split_once('\n').unwrap_or((refusal, ""));
            let error = Error::new(Code::Locked, said);
            return Err(if hint.is_empty() { error } else { error.hint(hint) });
        }
        away = match flow.state {
            State::Connect => away.or(Some(Instant::now())),
            _ => None,
        };
        // The list follows the flow's phase, whose clock starts with it.
        let next = flow.state.recovery().cloned();
        match (&mut run, next) {
            (Some((now, _)), Some(next)) if *now == next => {}
            (now, Some(next)) => {
                if now.is_none() {
                    ui.say_restore();
                    // The scripted device has no Mac that asks.
                    if demo {
                        ui.allow_now();
                    }
                    term::forget_typed();
                }
                buttons = next.way() != Way::Cable;
                // In recovery mode already: there is no way left to choose.
                (started, ask) = (false, false);
                go = ui.yes();
                *now = Some((next, Instant::now()));
            }
            (now, None) => {
                if now.take().is_some() && !matches!(flow.state, State::Found { .. }) {
                    ui.now(RESTARTING);
                }
            }
        }
        let seen = match &flow.state {
            State::Found { mode, .. } => Some(*mode),
            State::DfuAgain { seen, .. } => *seen,
            _ => None,
        };
        // The question, once the device has said which one it is.
        if let Some(device) = flow.state.device().filter(|_| ask && matches!(seen, Some(UsbMode::Normal | UsbMode::Installed | UsbMode::Install))) {
            ask = false;
            let sequence = device.sequence;
            if !through_recovery(ui, device)? {
                drop(handle);
                return alone(ui, global, sequence, demo);
            }
            ui.say_restore();
        }
        // Its system started again after a try: nothing restarts it before
        // Enter. Meanwhile it can go into DFU mode by hand.
        let waits = match &flow.state {
            _ if go || !matches!(seen, Some(UsbMode::Normal | UsbMode::Installed)) => None,
            State::Found { device, mode, restart, .. } => orchard_flow::rules::found(App::Launcher, &flow.options, device, *mode, *restart).can_continue.then_some(false),
            State::DfuAgain { recovery: None, awaits_start: true, .. } => Some(true),
            _ => None,
        };
        if waits.is_some() {
            if back.is_none() {
                why = for_device(if seen == Some(UsbMode::Normal) { "Your iPad started iPadOS again." } else { "Your iPad started again." }).to_owned();
                term::forget_typed();
                ui.didnt_work(&why, false);
            }
            back = waits;
            continue;
        }
        if back.take().is_some() {
            ui.didnt_work(&why, true);
            ui.now(for_device("Waiting for your iPad"));
        }
        let state = Some((std::mem::discriminant(&flow.state), seen));
        let first = std::mem::replace(&mut last, state) != state;
        match &flow.state {
            State::UsbAccessNeeded if first => {
                ui.warn("This computer needs to allow USB access for the device. Approving it asks for your password.");
                send(Event::Continue);
            }
            State::Found { mode: UsbMode::Dfu | UsbMode::PwnedDfu, .. } => {
                ui.step_over(TITLE_TEXT, Some(if buttons { REACHED } else { "Ready" }));
                ui.say_restore();
                return Ok(());
            }
            State::Found { device, mode, restart, .. } => {
                let view = orchard_flow::rules::found(App::Launcher, &flow.options, device, *mode, *restart);
                if view.can_continue {
                    if *mode != UsbMode::Recovery {
                        ui.now(RESTARTING);
                    }
                    if first {
                        send(Event::Continue);
                    }
                } else if view.next == orchard_flow::rules::Next::LinuxSteps {
                    let sequence = device.sequence;
                    drop(handle);
                    return alone(ui, global, sequence, demo);
                } else if !std::mem::replace(&mut stuck, true) {
                    ui.warn(&restart_it(device.sequence));
                }
            }
            State::DfuAgain { device, seen, awaits_start, recovery: None, .. } => {
                let sequence = device.sequence;
                // Linux didn't restart it, or tvOS can't be reached: by hand.
                if *seen == Some(UsbMode::Installed) {
                    if let Some(problem) = &flow.enter_problem {
                        ui.say(&format!("restart into recovery: {problem}"));
                        ui.warn("It couldn't restart into recovery, so the buttons do it.");
                        drop(handle);
                        return alone(ui, global, sequence, demo);
                    }
                }
                if flow.power_cord && matches!(seen, None | Some(UsbMode::Normal)) {
                    drop(handle);
                    return alone(ui, global, Sequence::Cable, demo);
                }
                if flow.enter_problem.is_some() && orchard_flow::device_locks() && !std::mem::replace(&mut locked, true) {
                    ui.warn(for_device("Unlock your iPad and tap **Trust**."));
                }
                if *seen != Some(UsbMode::Installed) && seen.is_some_and(orchard_flow::rules::user_restarts) && !std::mem::replace(&mut stuck, true) {
                    ui.warn(&restart_it(sequence));
                }
                if *awaits_start && !std::mem::replace(&mut started, true) {
                    send(Event::Continue);
                }
            }
            State::Restarting { slow: true, .. } if orchard_flow::device_locks() && !std::mem::replace(&mut locked, true) => {
                ui.warn(for_device("Unlock your iPad if it shows the Lock Screen."));
            }
            State::Unsupported { device, .. } => return Err(Error::new(Code::Unsupported, format!("{} isn't supported yet", device.name))),
            _ => {}
        }
    }
}

fn restart_it(sequence: Sequence) -> String {
    for_device(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(sequence))).to_owned()
}

/// The list with its fourth row half over, for a picture.
#[cfg(test)]
pub fn half_way(room: usize) -> Vec<String> {
    list(&by_hand(Sequence::HomePower), Some(3), 0.45, None, room)
}

/// Both ways as they are drawn, for the screens' own test.
#[cfg(test)]
pub fn shown_for_a_look(ui: &Ui) {
    let steps = by_hand(Sequence::HomePower);
    for (i, row) in steps.iter().enumerate() {
        for tenth in 0..10 {
            ui.step(TITLE_TEXT, |room| list(&steps, Some(i), if row.secs > 0 { tenth as f32 / 10. } else { 0. }, None, room));
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    ui.step_over(TITLE_TEXT, Some(REACHED));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole way with the scripted device (ORCHARD_DEMO_RECOVERY=again:
    /// the first try fails), to go through in a terminal: `cargo test -p
    /// orchard-cli --lib the_way_there -- --ignored --nocapture`.
    #[test]
    #[ignore = "draws on the terminal and waits for keys"]
    fn the_way_there() {
        use clap::Parser;
        let global = crate::args::Cli::try_parse_from(["orchard", "resize"]).ok().unwrap().global;
        let log = std::env::var_os("LOG").map(std::path::PathBuf::from);
        let ui = Ui::on(term::Term::new(log.as_deref()), "orchard resize");
        let ended = guided(&ui, &global, true, true).map_err(|e| e.message);
        ui.end(&format!("{ended:?}"));
    }

    fn plain(rows: Vec<String>) -> Vec<String> {
        rows.iter().map(|row| console::strip_ansi_codes(row).trim_end().to_owned()).collect()
    }

    #[test]
    fn one_list_from_the_start_to_the_end() {
        let steps = rows(recovery::rows(Sequence::HomePower));
        assert_eq!(
            plain(list(&steps, Some(0), 0., None, 76)),
            ["1  Press Enter to start", "2  Get ready                            3 s", "3  Hold Home and Power                  4 s", "4  Let go of Power, keep holding Home  12 s", "5  Let go when this changes"]
        );
        assert_eq!(
            plain(list(&steps, Some(2), 0.5, None, 76)),
            ["✓  Press Enter to start", "✓  Get ready", "3  Hold Home and Power                  2 s  ██████████░░░░░░░░░░", "4  Let go of Power, keep holding Home  12 s", "5  Let go when this changes"]
        );
    }

    #[test]
    fn the_buttons_alone_have_a_start_and_a_time_each() {
        for sequence in [Sequence::HomePower, Sequence::VolumeDownSide, Sequence::VolumeSequence, Sequence::MenuPlayPause] {
            let steps = by_hand(sequence);
            assert_eq!((steps[0].text.as_str(), steps[1].text.as_str(), steps[1].secs), ("Press Enter to start", "Get ready", 3));
            assert!(steps[1..steps.len() - 1].iter().all(|row| row.secs >= 3) && steps.last().unwrap().secs == 0, "{steps:?}");
            assert_eq!(steps.last().unwrap().text, "Let go when this changes");
        }
        assert_eq!(by_hand(Sequence::HomePower)[2], Row { text: "Hold Home and Power".into(), secs: 10 });
        assert_eq!(by_hand(Sequence::Cable).len(), 3, "the power cord needs no start");
    }

    #[test]
    fn the_list_fits_a_narrow_window() {
        let steps = by_hand(Sequence::VolumeSequence);
        for room in [24usize, 40, 57, 76] {
            for row in plain(list(&steps, Some(4), 0.3, Some("That didn't work. Press Enter to try again."), room)) {
                assert!(term::text_width(&row) <= room, "{room}: {row}");
            }
        }
    }
}
