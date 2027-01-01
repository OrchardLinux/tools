//! The device as it was found: where the system goes is settled before it
//! leaves its own system (split, erase, or skip), then the way room is
//! made. Every answer is one of the flow's own events on Found.
use super::device_step::brief;
use super::flow_view::{short, Act, Answer, Ask, Cx, End, FoundAsk, Local, Step, StepId};
use super::prompts::RECOMMENDED;
use super::storage::{all_of, Place};
use super::{step_start, step_system};
use orchard_cache::{Code, Error};
use orchard_flow::rules::{self, Choice, FoundView, Next, Storage};
use orchard_flow::{Device, Event, Helper, OsVersion, State, UsbMode};

/// The way for a device whose storage was split by an earlier install.
const SKIP: &str = "Skip this step";
const A11: &str = "If this iPhone had a passcode since its last restore, even one that was turned off again, iOS may stop starting and need a restore, which erases it.";

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    let State::Found { device, mode, confirm_skip, restart } = &flow.state else { unreachable!("a Found step") };
    if !cx.installer() {
        return step_start::found(cx);
    }
    if let Some(end) = step_system::problem(cx) {
        return Step::ends(end);
    }
    if flow.system_open() {
        return Step::reading("systems", "Reading the list of systems");
    }
    // A run that only makes room installs no system.
    if flow.options.only_room {
        return asked(cx, device, *mode, *confirm_skip, *restart);
    }
    // The system's name, what it needs and its account come with its release.
    if flow.release.is_none() {
        let mut step = Step::reading("release", "Reading the release");
        if let Some(system) = named(cx) {
            step = step.answered("system named", "System", system);
        }
        return step;
    }
    let mut step = asked(cx, device, *mode, *confirm_skip, *restart);
    if let Some(system) = named(cx) {
        step.said.insert(0, super::flow_view::Said { key: "system named".into(), what: super::flow_view::What::Answered("System".into(), system) });
    }
    step
}

/// The system the flags named, for its own step: nobody was asked.
fn named(cx: &Cx) -> Option<String> {
    let flow = cx.flow;
    let asked = flow.asks_system && flow.only_system.is_none();
    let name = (!asked).then(|| cx.system()).filter(|name| name != "the system")?;
    // With its version, once its release says it.
    let version = flow.release.as_ref().map(|release| release.version.as_str()).unwrap_or_default();
    Some(format!("{name} {version}").trim_end().to_owned())
}

fn asked(cx: &Cx, device: &Device, mode: UsbMode, confirm_skip: bool, restart: bool) -> Step {
    let (flow, answers) = (cx.flow, &cx.program.answers);
    let name = cx.system();
    // A kernel built here is for its boards only.
    if let Some((platform, boards)) = answers.kernel.as_ref().filter(|(_, boards)| !boards.contains(&device.board)) {
        return Step::fails(Error::new(Code::InvalidInput, format!("the kernel was built for {platform} ({}), and this {} is {}", boards.join(", "), device.name, device.board)).hint(format!("Name the device: --device {}", device.board)));
    }
    if confirm_skip {
        let told = vec![
            format!("{name} can only be installed into storage that has been split off for it. That happens once, during the first install."),
            cx.says("Only skip it if this iPad has been set up before."),
        ];
        return Step::new(StepId::SkipConfirm, "skip?").ask(Ask::Pick { title: "Skip this step?".into(), told, names: vec!["Don't skip".into(), "Skip".into()] });
    }
    if flow.confirming_a11 {
        let rows = vec![("Yes, or not sure".to_owned(), "leave".to_owned()), ("No, never".to_owned(), "go on".to_owned())];
        return Step::new(StepId::PasscodeHistory, "a11").notice("a11", A11).ask(Ask::Select { title: "Was a passcode set since the last restore?".into(), rows, on: 0 });
    }
    let view = rules::found(orchard_flow::App::Installer, &flow.options, device, mode, restart);
    let starting = cx.says("Starting your iPad");
    // Less than the system needs is no size for it. (A run that only makes
    // room has no system: any size goes, 0 gives it all back.)
    if let Some(Some(gb)) = answers.split.filter(|size| !flow.options.only_room && size.is_some_and(|gb| gb < flow.space.minimum_gb())) {
        return Step::fails(Error::new(Code::InvalidInput, format!("{name} needs {} GB, not {gb}", flow.space.minimum_gb())).hint("Nothing was changed."));
    }
    // The install's worker opens its install system by itself. (One the
    // person was asked to restart says so below.)
    if mode == UsbMode::Install && !restart && !flow.options.stop_in_dfu {
        return Step::waiting("found install", starting);
    }
    if let Some(step) = super::step_dfu::start_way(cx) {
        return step;
    }
    // The one thing the screen offers goes without a question.
    // (Where only room is made, the way to make it is asked first.)
    if let Some(event) = flow.unasked(cx.program.app).filter(|_| !flow.options.only_room) {
        return Step::waiting("found goes on", starting).sends([event]);
    }
    // Where the system goes: the flow's rows, the same on every device.
    // None: it isn't asked here (a disk file is the answer already, or
    // nothing leads on from this mode).
    let rows = flow.storage_choices(cx.program.app).filter(|_| !answers.disk);
    let runs = mode == UsbMode::Normal;
    // A Linux of ours runs and lists the storage: settled on the real thing.
    if mode == UsbMode::Installed && rows.is_some() && !orchard_flow::takes_own_system(device) && cx.local.found == FoundAsk::Wish && !skips(cx) && !makes_room(cx) {
        if flow.reading_storage {
            return Step::waiting("found reads", "Reading the storage");
        }
        if let Some(place) = place(cx, device, &view) {
            return Step::new(StepId::Wish, "found place").ask(Ask::Place(place, false));
        }
    }
    if !view.can_continue && rows.is_none() {
        let waits = Step::waiting(format!("found waits {mode:?} {restart}"), cx.says("Waiting for it to start iPadOS")).for_device();
        return match view.next {
            Next::PasscodeBlocksPalera1n => Step::fails(Error::new(Code::NeedsInput, "Turn off the passcode to use palera1n").hint(rules::passcode_message(device))),
            Next::VersionUnsupported if makes_room(cx) => {
                Step::fails(Error::new(Code::Unsupported, cx.says("This iPadOS version can't be resized yet")).hint("Supported devices: https://github.com/OrchardLinux/orchard/blob/main/docs/compatibility.md"))
            }
            Next::LinuxRunning | Next::LinuxSteps => waits.notice("linux runs", orchard_flow::linux_running_text(device.model)),
            _ if view.board_notice => waits
                .notice("board", cx.says("Your iPad starts Linux through usbliter8: you need an RP2350 board with it, between your iPad and this computer."))
                .notice("restart first", cx.says(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(device.sequence)))),
            _ => waits.notice("restart first", cx.says(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(device.sequence)))),
        };
    }
    let choices = routes(cx, device, runs);
    // The flags answer: room is made, or the storage is as it is.
    let wish = match (cx.local.found, &rows) {
        // Only room is made: by which way is the one question.
        (FoundAsk::Wish, _) if flow.options.only_room => FoundAsk::Route,
        (asked, _) if flow.options.only_room => asked,
        (_, None) => return Step::new(StepId::Wait, "found skips").sends(skip(&view)),
        _ if skips(cx) => return Step::new(StepId::Wait, "found skips").sends(skip(&view)),
        // (A 32-bit board has no way to make room that is asked for here:
        // its --split is the consent for its own iOS to shrink, on the way.)
        (FoundAsk::Wish, _) if makes_room(cx) && (device.arm || orchard_flow::takes_own_system(device)) => return Step::new(StepId::Wait, "found skips").sends(skip(&view)),
        (FoundAsk::Wish, _) if makes_room(cx) => FoundAsk::Route,
        (asked, _) => asked,
    };
    match wish {
        FoundAsk::Wish => storage(cx, &rows.expect("asked"), format!("found wish {name}"), view.can_skip),
        FoundAsk::Erase => {
            let things = match &flow.storage {
                Some(layout) if mode == UsbMode::Installed => all_of(layout, cx.os()),
                _ => vec![format!("{}, your apps and data", cx.os())],
            };
            Step::new(StepId::EraseOwn, "found erase").ask(Ask::Erase { things, notes: erase_notes(cx), above: None })
        }
        FoundAsk::Route => route(cx, device, runs, &choices, &view),
        FoundAsk::Go => go(cx, device, &view),
    }
}

/// Whether the flags leave the storage as it is.
fn skips(cx: &Cx) -> bool {
    let answers = &cx.program.answers;
    !makes_room(cx) && (answers.no_split || answers.yes)
}

/// Whether the flags ask for room.
fn makes_room(cx: &Cx) -> bool {
    let answers = &cx.program.answers;
    answers.split.is_some() || answers.access.is_some()
}

/// The events of "the storage is as it is": the round for the install.
fn skip(view: &FoundView) -> Vec<Event> {
    if view.can_skip { vec![Event::Skip, Event::ConfirmSkip] } else { vec![Event::Continue] }
}

/// The events of "make room": from pwned DFU mode the install would come
/// next, so it is asked for by name there.
fn room(view: &FoundView) -> Vec<Event> {
    vec![if view.can_make_room { Event::MakeRoom } else { Event::Continue }]
}

/// The ways to make room that fit the device as it is.
fn routes(cx: &Cx, device: &Device, runs: bool) -> Vec<Helper> {
    let mut ways = rules::helper_choices(device, runs);
    // A way the run would leave the flow for is none the demo plays: it
    // would go on outside it, for real.
    if cx.program.demo {
        ways.retain(|helper| other_way(cx, *helper).is_none());
    }
    ways
}

/// The Storage question: the flow's rows ([`orchard_flow::Flow::storage_choices`]),
/// each with the same words wherever it is asked. One that can't be taken
/// is greyed where it stands, and the first that can is lit.
/// `confirms`: skipping is asked once more by the flow.
pub fn storage(cx: &Cx, rows: &[Choice<Storage>], key: String, confirms: bool) -> Step {
    let erases = cx.flow.erase_offered(cx.program.app);
    // Rows whose own question follows leave nothing behind.
    let asks = rows.iter().enumerate().filter(|(_, row)| (row.value == Storage::Erase && erases) || (row.value == Storage::Skip && confirms)).map(|(i, _)| i).collect();
    let on = rows.iter().position(|row| row.selected).unwrap_or(0);
    let rows = rows.iter().map(|row| {
        let (name, hint) = words(cx, row.value);
        let off = (!row.available).then(|| hint.clone());
        (name, hint, off)
    });
    Step::new(StepId::Wish, key).ask(Ask::List { title: "Storage".into(), rows: rows.collect(), asks, on })
}

/// A row's name and what it means.
fn words(cx: &Cx, row: Storage) -> (String, String) {
    let (os, name) = (cx.os(), cx.system());
    match row {
        Storage::Split => ("Split the storage".to_owned(), format!("{os} gives up space for {name}")),
        Storage::Erase => (format!("Erase {os}"), "everything on it goes".to_owned()),
        Storage::DiskFile => (super::prompts::DISK_FILE.to_owned(), cx.says("iPadOS stays as it is")),
        Storage::Skip => (SKIP.to_owned(), cx.says("only if this iPad has been set up before")),
    }
}

/// Whether the flow offers the disk file where it stands.
pub fn offers_disk(cx: &Cx) -> bool {
    cx.flow.storage_choices(cx.program.app).is_some_and(|rows| rows.iter().any(|row| row.value == Storage::DiskFile && row.available))
}

/// The Storage question for a device the install takes whole, where it is
/// asked away from Found (its steps into download mode, its install
/// system): the same rows. The flags answer it with the device itself.
pub fn whole(cx: &Cx) -> Option<Step> {
    let flow = cx.flow;
    let device = cx.device().filter(|device| orchard_flow::takes_own_system(device) && !matches!(flow.state, State::Found { .. }))?;
    let rows = flow.storage_choices(cx.program.app)?;
    let _ = device;
    let answers = &cx.program.answers;
    if answers.disk {
        return None;
    }
    if cx.yes() || answers.script || answers.no_split || answers.split.is_some() {
        return Some(Step::new(StepId::Wait, "storage whole").sends([Event::TakeDevice]));
    }
    // The disk file's row is the release's to grey.
    if flow.release.is_none() {
        return Some(Step::reading("release", "Reading the release"));
    }
    Some(storage(cx, &rows, format!("storage whole {}", cx.system()), false))
}

/// The row taken, where it can be.
fn taken(cx: &Cx, at: usize) -> Option<Storage> {
    let rows = cx.flow.storage_choices(cx.program.app)?;
    rows.get(at).filter(|row| row.available).map(|row| row.value)
}

/// The storage a running Linux of ours lists, as the install would leave it.
fn place(cx: &Cx, device: &Device, view: &FoundView) -> Option<Place> {
    let flow = cx.flow;
    let layout = flow.storage.as_ref()?;
    let place = Place::of(layout, cx.os(), &cx.system()).filter(|_| layout.goes_in(&flow.space))?;
    let _ = view;
    Some(Place { resizable: !routes(cx, device, false).is_empty(), erasable: flow.erase_offered(cx.program.app), disk: offers_disk(cx), ..place })
}

/// What to know before the device's own system is erased.
pub fn erase_notes(cx: &Cx) -> Vec<String> {
    let (os, word) = (cx.os(), cx.word());
    let mut notes = vec![
        format!("**Back up your {word} first.** To get {os} back, restore it with Finder or Apple Devices."),
        format!("From then on your {word} only starts with a computer: orchard launch."),
    ];
    if cx.flow.touch_id_calibrated() {
        notes.push(format!("Touch ID in Linux needs this {word}'s **FSCl.bin**. Save it from {os} first: only restoring {os} brings it back."));
    }
    notes
}

/// A route's name in the question.
pub fn route_name(helper: Helper) -> &'static str {
    match helper {
        Helper::Ramdisk => "Ramdisk",
        Helper::Palera1n => "palera1n",
        Helper::Checkra1n => "checkra1n",
        Helper::Dopamine => "Dopamine",
        Helper::Amethyst => "Amethyst",
    }
}

/// The iOS versions a route works on: "iOS 12 to 14", "iOS 15 or later".
fn works_on(device: &Device, helper: Helper) -> Option<String> {
    let versions = &device.routes.access.iter().find(|a| a.helper == helper)?.versions;
    let os = if device.model.is_apple_tv() { "tvOS" } else { "iOS" };
    let first = versions.iter().map(|v| v.0).min()?.0;
    // An open end counts as the last.
    let last = versions.iter().map(|v| v.1.map(|end| end.0)).reduce(|a, b| a.zip(b).map(|(a, b)| a.max(b)))?;
    Some(match last {
        None => format!("{os} {first} or later"),
        Some(last) if last == first => format!("{os} {first}"),
        Some(last) => format!("{os} {first} to {last}"),
    })
}

/// "Access method": asked where more than one way fits; the flags' way,
/// or the recommended one with --yes, is taken without it.
fn route(cx: &Cx, device: &Device, runs: bool, choices: &[Helper], view: &FoundView) -> Step {
    let answers = &cx.program.answers;
    // Taken without a question: the way in effect from now on, and on.
    let take = |helper: Helper, said: Option<String>| {
        if other_way(cx, helper).is_some() {
            return off(cx, device, helper);
        }
        let mut step = go(cx, device, view);
        if cx.flow.options.helper != Some(helper) {
            step.send.splice(0..0, chosen(cx, helper));
        }
        if let Some(said) = said {
            step = step.notice("route", said);
        }
        step
    };
    // Chosen at the question, and the command's own from here.
    if let Some(helper) = cx.local.away {
        return off(cx, device, helper);
    }
    if let Some(helper) = answers.access {
        if choices.contains(&helper) {
            return take(helper, None);
        }
        if helper == Helper::Ramdisk {
            return Step::fails(Error::new(Code::Unsupported, format!("the ramdisk doesn't start on the {}", short(device))));
        }
        let said = format!("{} doesn't work on this {} with its {}, so another way is taken.", route_name(helper), cx.word(), cx.os());
        if let Some(first) = choices.first().filter(|_| answers.yes || choices.len() == 1) {
            return take(*first, Some(said));
        }
    }
    let Some(first) = choices.first() else {
        return Step::fails(Error::new(Code::Unsupported, format!("nothing resizes this {} with the {} it runs", device.name, cx.os())));
    };
    if choices.len() == 1 || answers.yes {
        return take(*first, None);
    }
    let hint = |helper: Helper| {
        let needs = if helper.is_app() { "Apple ID, app" } else { "DFU" };
        (!runs).then(|| works_on(device, helper)).flatten().unwrap_or_else(|| needs.to_owned())
    };
    let rows = choices.iter().enumerate().map(|(i, h)| (format!("{}{}", route_name(*h), if i == 0 { RECOMMENDED } else { "" }), hint(*h))).collect();
    Step::new(StepId::Route, "found route").ask(Ask::Select { title: "Access method".into(), rows, on: 0 })
}

/// The run ends for a way with an app. palera1n and checkra1n take the
/// first device they find: every other iPhone or iPad goes first, asked
/// here, before the steps into DFU mode, and it goes on by itself once
/// they are unplugged.
fn off(cx: &Cx, device: &Device, helper: Helper) -> Step {
    let beside = &cx.flow.beside;
    if !matches!(helper, Helper::Palera1n | Helper::Checkra1n) || beside.is_empty() {
        let step = Step::ends(End::Route(helper));
        return match &cx.local.unplug {
            Some(title) => step.answered("unplugged", title, "Unplugged"),
            None => step,
        };
    }
    let title = match &beside[..] {
        [one] if !one.name.is_empty() => format!("Unplug your {}", brief(&one.name)),
        [_] => "Unplug the other device".to_owned(),
        _ => "Unplug the other devices".to_owned(),
    };
    let why = format!("Only the {} can be connected for this.", brief(&device.name));
    let mut step = Step::new(StepId::Wait, format!("unplug {title}")).ask(Ask::Steps { title: title.clone(), rows: Vec::new(), at: None, done: 0., note: Some(why), enter: false, numbered: false });
    step.local = Some(Local { unplug: Some(title), ..cx.local.clone() });
    step
}

/// `resize` makes room with the flow's ramdisk route; the routes that put
/// an app on the device are the command's own from there.
fn other_way(cx: &Cx, helper: Helper) -> Option<End> {
    (cx.program.ends == super::flow_view::EndsAt::Room && helper != Helper::Ramdisk).then_some(End::Route(helper))
}

/// The events that make `helper` the way in effect.
fn chosen(cx: &Cx, helper: Helper) -> Vec<Event> {
    let options = orchard_flow::Options { helper: Some(helper), ..cx.flow.options.clone() };
    vec![Event::SetOptions(options), Event::OptionsDone]
}

/// The way is chosen: on to it, with the one question a device that
/// doesn't say its version leaves.
fn go(cx: &Cx, device: &Device, view: &FoundView) -> Step {
    let (flow, answers) = (cx.flow, &cx.program.answers);
    if view.version_question && matches!(device.os, OsVersion::Unknown) {
        return match answers.ios {
            Some(os) => Step::waiting("found version", cx.says("Looking for your iPad")).sends([Event::SelectVersion(os)]),
            None => {
                let rows = vec![("15 or later".to_owned(), String::new()), ("12 to 14".to_owned(), String::new())];
                Step::new(StepId::IosVersion, "found ios").ask(Ask::Select { title: cx.says("Which iPadOS is on it?"), rows, on: 0 })
            }
        };
    }
    // An app is put on it as it runs; the other ways begin with DFU mode.
    match flow.helper().is_some_and(Helper::is_app) {
        true => Step::waiting("found goes", cx.says("Looking for your iPad")).sends(room(view)),
        false => Step::new(StepId::Wait, "found goes").sends(room(view)),
    }
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let flow = cx.flow;
    // Asked again on the install system, which couldn't read the storage.
    let State::Found { device, mode, restart, .. } = &flow.state else {
        return match (step.id, answer) {
            (StepId::Wish, Answer::Row(i)) if taken(cx, i) == Some(Storage::DiskFile) => Act::send([Event::UseDiskFile]),
            // A device the install takes whole: the answer, no approval.
            (StepId::Wish, Answer::Row(i)) if taken(cx, i) == Some(Storage::Erase) => Act::send([Event::TakeDevice]),
            (StepId::Wish, Answer::Left) => super::step_device::leave(cx),
            _ => Act::default(),
        };
    };
    let view = rules::found(orchard_flow::App::Installer, &flow.options, device, *mode, *restart);
    let local = |found: FoundAsk| Local { found, ..cx.local.clone() };
    let runs = *mode == UsbMode::Normal;
    match (step.id, answer) {
        // The storage a running Linux lists.
        (StepId::Wish, Answer::Install) => Act::send(skip(&view)).with(Local { placed: true, ..cx.local.clone() }),
        (StepId::Wish, Answer::Disk) if offers_disk(cx) => Act::send([Event::UseDiskFile]),
        (StepId::Wish, Answer::Resize) => Act::local(local(FoundAsk::Route)),
        (StepId::Wish, Answer::EraseAll) => Act::local(local(FoundAsk::Erase)),
        (StepId::Wish, Answer::Row(i)) => match taken(cx, i) {
            Some(Storage::Split) => Act::local(local(FoundAsk::Route)),
            Some(Storage::Erase) if flow.erase_offered(cx.program.app) => Act::local(local(FoundAsk::Erase)),
            // A device the install takes whole: the flow asks before it erases.
            Some(Storage::Erase) => Act::send([Event::TakeDevice]),
            Some(Storage::DiskFile) => Act::send([Event::UseDiskFile]),
            // Asked once more where the flow does; else on, as it is.
            Some(Storage::Skip) => Act::send([if view.can_skip { Event::Skip } else { Event::Continue }]),
            None => Act::default(),
        },
        (StepId::SkipConfirm, Answer::Row(1)) => Act::send([Event::ConfirmSkip]).says("storage skipped", "Storage", SKIP),
        (StepId::SkipConfirm, _) => Act::send([Event::CancelSkip]),
        (StepId::EraseOwn, Answer::Word) => Act::send([Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]),
        (StepId::EraseOwn, Answer::Left) => Act::local(local(FoundAsk::Wish)),
        (StepId::Route, Answer::Row(i)) => match routes(cx, device, runs).get(i) {
            Some(helper) if other_way(cx, *helper).is_some() => Act::local(Local { away: Some(*helper), ..cx.local.clone() }),
            Some(helper) => Act::send(chosen(cx, *helper)).with(local(FoundAsk::Go)),
            None => Act::default(),
        },
        (StepId::IosVersion, Answer::Row(i)) => Act::send([Event::SelectVersion(if i == 0 { OsVersion::AtLeast15 } else { OsVersion::Below15 })]),
        (StepId::PasscodeHistory, Answer::Row(1)) => Act::send([Event::ConfirmA11(false)]),
        (StepId::PasscodeHistory, _) => Act { send: vec![Event::ConfirmA11(true)], end: Some(End::Left("Nothing was changed".into())), ..Act::default() },
        (_, Answer::Left) => Act::left(),
        _ => Act::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::flow_view::tests::{device, flow, program};
    use super::super::flow_view::{view, Answers, Program};
    use super::*;
    use orchard_flow::App;

    fn found(mode: UsbMode) -> orchard_flow::Flow {
        let mut flow = flow(State::Found { device: device(), mode, confirm_skip: false, restart: false });
        flow.at = Some((device().id, mode));
        flow.options.settles_storage = true;
        flow
    }

    /// The same four rows in the same order and words wherever the storage
    /// is asked; what can't be taken there is greyed, and the first that
    /// can is lit.
    #[test]
    fn the_storage_question_has_the_same_rows_everywhere() {
        let rows = |flow: &orchard_flow::Flow| match view(flow, &program(App::Installer), &Local::default()).ask {
            Ask::List { title, rows, on, .. } => {
                assert_eq!(title, "Storage");
                (rows.iter().map(|(name, ..)| name.clone()).collect::<Vec<_>>(), rows.iter().map(|(.., off)| off.is_none()).collect::<Vec<_>>(), on)
            }
            other => panic!("{other:?}"),
        };
        let names = ["Split the storage", "Erase iPadOS", "A disk file on this computer", "Skip this step"];
        // An iPad running iPadOS: every row.
        assert_eq!(rows(&found(UsbMode::Normal)), (names.map(str::to_owned).to_vec(), vec![true; 4], 0));
        // A 32-bit board in pwned DFU mode: nothing splits or erases it.
        let mut phone = found(UsbMode::PwnedDfu);
        let old = Device { arm: true, routes: orchard_flow::Routes { access: Vec::new(), boot: vec![orchard_flow::Start::Ibss], kdfu: true, from_dfu: false }, ..device() };
        phone.state = State::Found { device: old.clone(), mode: UsbMode::PwnedDfu, confirm_skip: false, restart: false };
        let (shown, can, on) = rows(&phone);
        assert_eq!((shown, can, on), (names.map(str::to_owned).to_vec(), vec![false, false, true, true], 2));
        // A greyed row keeps its own words, and can't be taken.
        let step = view(&phone, &program(App::Installer), &Local::default());
        let Ask::List { rows: list, .. } = &step.ask else { panic!("{step:?}") };
        assert_eq!(list[0].2.as_deref(), Some("iPadOS gives up space for Omarchy A"));
        let cx = Cx { flow: &phone, program: &program(App::Installer), local: &Local::default() };
        assert!(act(&cx, &step, Answer::Row(0)).send.is_empty() && act(&cx, &step, Answer::Row(0)).local.is_none());
        // The disk file is the flow's event; skipping goes on where the
        // flow has nothing more to ask.
        assert_eq!(act(&cx, &step, Answer::Row(2)).send, [Event::UseDiskFile]);
        assert_eq!(act(&cx, &step, Answer::Row(3)).send, [Event::Continue]);
        // The flags still answer it.
        let yes = Program { answers: Answers { yes: true, ..Default::default() }, ..program(App::Installer) };
        assert_eq!(view(&phone, &yes, &Local::default()).send, [Event::Continue]);
        let disk = Program { answers: Answers { disk: true, ..Default::default() }, ..program(App::Installer) };
        assert_eq!(view(&phone, &disk, &Local::default()).send, [Event::Continue]);
    }

    /// tools#453: an iPad only the resize app splits, with an iPadOS the
    /// app doesn't cover. In iPadOS the run waited for a restart for good;
    /// it asks now, and the whole iPad can be chosen.
    #[test]
    fn an_ipad_no_helper_fits_is_asked_and_can_be_erased() {
        use orchard_flow::{Access, Helper, OsVersion, Routes, Start, Version};
        let access = vec![Access { named: false, helper: Helper::Dopamine, versions: vec![(Version(15, 0, 0), Some(Version(18, 7, 1)))] }];
        let pro = Device { os: OsVersion::Exact(Version(26, 2, 0)), routes: Routes { access, boot: vec![Start::Ibss], kdfu: false, from_dfu: false }, ..device() };
        for mode in [UsbMode::Normal, UsbMode::PwnedDfu] {
            let mut flow = found(mode);
            flow.state = State::Found { device: pro.clone(), mode, confirm_skip: false, restart: false };
            let step = view(&flow, &program(App::Installer), &Local::default());
            let Ask::List { rows, on, .. } = &step.ask else { panic!("{mode:?}: {step:?}") };
            assert_eq!((rows.iter().map(|(.., off)| off.is_none()).collect::<Vec<_>>(), *on), (vec![false, true, true, true], 1), "{mode:?}");
            let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
            let erase = act(&cx, &step, Answer::Row(1)).local.expect("the word is asked");
            let word = view(&flow, &program(App::Installer), &erase);
            assert_eq!(word.id, StepId::EraseOwn, "{mode:?}");
            let cx = Cx { flow: &flow, program: &program(App::Installer), local: &erase };
            assert_eq!(act(&cx, &word, Answer::Word).send, [Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
        }
        // From pwned DFU mode "Skip this step" goes on into the install (it
        // did nothing there).
        let mut flow = found(UsbMode::PwnedDfu);
        flow.state = State::Found { device: pro, mode: UsbMode::PwnedDfu, confirm_skip: false, restart: false };
        let step = view(&flow, &program(App::Installer), &Local::default());
        let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
        assert_eq!(act(&cx, &step, Answer::Row(3)).send, [Event::Continue]);
    }

    /// The install system couldn't read the storage: the question again,
    /// with what it said, and only the disk file to take.
    #[test]
    fn an_unreadable_storage_asks_again_with_only_the_disk_file() {
        use orchard_flow::Account;
        let mut flow = found(UsbMode::Install);
        flow.state = State::CreateAccount { device: device(), account: Account::default(), env: None, erase_approved: false, slow: false };
        flow.storage_unreadable = Some(device().id);
        flow.install_problem = Some("Storage did not come up within 30 s".into());
        let done = Local { account: super::super::flow_view::AccountAt::Done, ..Local::default() };
        let step = view(&flow, &program(App::Installer), &done);
        let Ask::List { title, rows, on, .. } = &step.ask else { panic!("{step:?}") };
        assert_eq!((title.as_str(), *on), ("Storage", 2));
        assert_eq!(rows.iter().map(|(name, _, off)| (name.as_str(), off.is_none())).collect::<Vec<_>>(), [("Split the storage", false), ("Erase iPadOS", false), ("A disk file on this computer", true), ("Skip this step", false)]);
        assert!(step.notices.iter().any(|said| said.what == super::super::flow_view::What::Warn("Storage did not come up within 30 s".into())), "{:?}", step.notices);
        assert_eq!(super::super::flow_view::act(&flow, &program(App::Installer), &done, &step, Answer::Row(2)).send, [Event::UseDiskFile]);
        // Nobody to ask: it ends, and says that nothing was written.
        let yes = Program { answers: Answers { yes: true, password: Some("correct horse".into()), pin: Some("123456".into()), ssh: Some(true), ..Default::default() }, ..program(App::Installer) };
        let Some(End::Failed(error)) = view(&flow, &yes, &done).end else { panic!() };
        assert_eq!(error.message, "Omarchy A couldn't be installed: Storage did not come up within 30 s");
        assert_eq!(error.hint.as_deref(), Some("Nothing was written to the iPad."));
    }

    #[test]
    fn the_flags_answer_the_storage_question() {
        let with = |answers: Answers| Program { answers, ..program(App::Installer) };
        let flow = found(UsbMode::Normal);
        for answers in [Answers { no_split: true, ..Default::default() }, Answers { yes: true, ..Default::default() }] {
            let step = view(&flow, &with(answers), &Local::default());
            assert_eq!((step.ask, step.send), (Ask::Nothing, vec![Event::Skip, Event::ConfirmSkip]));
        }
        // Skipping is asked once more, and its answer is the flow's.
        let mut asked = found(UsbMode::Normal);
        asked.state = State::Found { device: device(), mode: UsbMode::Normal, confirm_skip: true, restart: false };
        let step = view(&asked, &program(App::Installer), &Local::default());
        assert!(matches!(&step.ask, Ask::Pick { title, names, .. } if title == "Skip this step?" && names == &["Don't skip", "Skip"]), "{step:?}");
        let cx = Cx { flow: &asked, program: &program(App::Installer), local: &Local::default() };
        assert_eq!(act(&cx, &step, Answer::Row(1)).send, [Event::ConfirmSkip]);
        assert_eq!(act(&cx, &step, Answer::Left).send, [Event::CancelSkip]);
    }

    #[test]
    fn a_device_that_runs_something_else_is_waited_for() {
        let step = view(&found(UsbMode::Pongo), &program(App::Installer), &Local::default());
        assert!(step.waits && step.ask == Ask::Nothing && step.notices.iter().any(|said| said.key == "restart first"), "{step:?}");
    }

    /// A Linux of ours runs and lists the storage: where the system goes is
    /// settled on it, before the device leaves it.
    #[test]
    fn a_running_linux_settles_the_storage_on_what_it_lists() {
        let mut flow = found(UsbMode::Installed);
        flow.options.restart_linux = true;
        flow.runs = Some("Debian".into());
        flow.reading_storage = true;
        assert_eq!(view(&flow, &program(App::Installer), &Local::default()).live, Some(super::super::flow_view::Live::Now("Reading the storage".into())));
        flow.reading_storage = false;
        flow.storage = Some(super::super::flow_view::tests::existing());
        let step = view(&flow, &program(App::Installer), &Local::default());
        let Ask::Place(place, false) = &step.ask else { panic!("{step:?}") };
        assert!(place.erased() == ["Debian (31 GB)"] && place.resizable && place.erasable, "{place:?}");
        assert!(step.said.iter().any(|said| said.what == super::super::flow_view::What::Answered("Device".into(), "iPad · Debian".into())), "{:?}", step.said);
        let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
        // As it is: the flow's own skip, which agrees on this place.
        assert_eq!(act(&cx, &step, Answer::Install).send, [Event::Skip, Event::ConfirmSkip]);
        // Everything on it instead: named from what was listed.
        let erase = act(&cx, &step, Answer::EraseAll).local.expect("asked next");
        let step = view(&flow, &program(App::Installer), &erase);
        assert!(matches!(&step.ask, Ask::Erase { things, .. } if things == &["iPadOS (96 GB), your apps and data", "BOOT (1 GB)", "Debian (31 GB)"]), "{step:?}");
        // Room first: only the ways that start from DFU mode, each with the iOS it is for.
        let room = act(&cx, &step, Answer::Left).local.expect("back");
        assert_eq!(room.found, FoundAsk::Wish);
        let resize = Local { found: FoundAsk::Route, ..Local::default() };
        let step = view(&flow, &program(App::Installer), &resize);
        match &step.ask {
            Ask::Select { title, rows, .. } => assert!(title == "Access method" && rows.iter().all(|(_, hint)| hint.starts_with("iOS ")), "{rows:?}"),
            // One way only: taken without a question.
            Ask::Nothing => assert!(!step.send.is_empty(), "{step:?}"),
            other => panic!("{other:?}"),
        }
    }

    /// A run that only makes room asks for the way and nothing else; a way
    /// with an app is the command's own from there.
    #[test]
    fn a_resize_asks_only_how_room_is_made() {
        use super::super::flow_view::EndsAt;
        let mut flow = found(UsbMode::Normal);
        flow.options = orchard_flow::Options { only_room: true, wait_for_start: true, recommend_named: true, ..Default::default() };
        flow.release = None;
        let room = Program { ends: EndsAt::Room, ..program(App::Installer) };
        let step = view(&flow, &room, &Local::default());
        let Ask::Select { title, rows, .. } = &step.ask else { panic!("{step:?}") };
        assert!(title == "Access method" && rows.iter().any(|(name, hint)| name == "Dopamine" && hint == "Apple ID, app"), "{rows:?}");
        let app = rows.iter().position(|(name, _)| name == "Dopamine").unwrap();
        let cx = Cx { flow: &flow, program: &room, local: &Local::default() };
        let chosen = act(&cx, &step, Answer::Row(app)).local.expect("the way chosen");
        assert!(matches!(view(&flow, &room, &chosen).end, Some(End::Route(Helper::Dopamine))));
        // A way that takes the first device it finds: every other one is
        // unplugged first, and it goes on by itself once they are.
        let palera1n = Local { away: Some(Helper::Palera1n), ..Local::default() };
        let mut crowded = flow.clone();
        crowded.beside = vec![orchard_flow::Other { name: "iPhone X (Global)".into(), mode: "ios".into(), held_by: None }];
        let unplug = view(&crowded, &room, &palera1n);
        let Ask::Steps { title, note, enter: false, .. } = &unplug.ask else { panic!("{unplug:?}") };
        assert_eq!((title.as_str(), note.as_deref()), ("Unplug your iPhone X", Some("Only the iPad can be connected for this.")));
        assert!(unplug.end.is_none());
        crowded.beside.push(orchard_flow::Other { name: "iPad".into(), mode: "dfu".into(), held_by: None });
        assert!(matches!(&view(&crowded, &room, &palera1n).ask, Ask::Steps { title, .. } if title == "Unplug the other devices"));
        // Esc leaves it with nothing done.
        let cx = Cx { flow: &crowded, program: &room, local: &palera1n };
        assert!(matches!(super::super::flow_view::act(&crowded, &room, &palera1n, &unplug, Answer::Left).end, Some(End::Left(_))));
        let _ = cx;
        let after = view(&flow, &room, &unplug.local.clone().unwrap());
        assert!(matches!(after.end, Some(End::Route(Helper::Palera1n))));
        assert!(after.said.iter().any(|said| said.what == super::super::flow_view::What::Answered("Unplug your iPhone X".into(), "Unplugged".into())), "{:?}", after.said);
        // The app-store ways put their app on the one device they are given.
        assert!(matches!(view(&crowded, &room, &chosen).end, Some(End::Route(Helper::Dopamine))));
        // In an install the same answer is the flow's.
        let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
        assert!(act(&cx, &step, Answer::Row(app)).end.is_none());
    }

    /// A 32-bit board running iOS is asked how it starts for an install; a
    /// resize that its iOS can't take is refused with no question before it.
    #[test]
    fn how_it_starts_is_asked_only_where_something_goes_on() {
        use orchard_flow::{Options, Routes, Start, Version};
        let phone = Device { arm: true, os: OsVersion::Exact(Version(10, 3, 4)), routes: Routes { access: Vec::new(), boot: vec![Start::Ibss], kdfu: true, from_dfu: false }, ..device() };
        let mut flow = flow(State::Found { device: phone.clone(), mode: UsbMode::Normal, confirm_skip: false, restart: false });
        flow.at = Some((phone.id.clone(), UsbMode::Normal));
        flow.options = Options { wait_for_start: true, ..Default::default() };
        assert!(flow.asks_start_way(App::Installer) && flow.asks_start_way(App::Launcher));
        flow.options.only_room = true;
        assert!(!flow.asks_start_way(App::Installer));
    }

    /// A resize takes any size, 0 for the whole disk back; an install takes
    /// none under what its system needs.
    #[test]
    fn a_resize_takes_a_size_under_what_a_system_needs() {
        use super::super::flow_view::EndsAt;
        let mut flow = found(UsbMode::Normal);
        let mut install = program(App::Installer);
        install.answers.split = Some(Some(0));
        assert!(matches!(view(&flow, &install, &Local::default()).end, Some(End::Failed(_))));
        flow.options = orchard_flow::Options { only_room: true, wait_for_start: true, ..Default::default() };
        flow.release = None;
        let room = Program { ends: EndsAt::Room, ..install };
        let step = view(&flow, &room, &Local::default());
        assert!(!matches!(step.end, Some(End::Failed(_))), "{step:?}");
    }

    /// A 32-bit board in pwned DFU mode: the ramdisk starts from there, with
    /// no restart into iOS that it would never come back from.
    #[test]
    fn a_resize_starts_the_ramdisk_from_a_32_bit_boards_pwned_dfu_mode() {
        use super::super::flow_view::EndsAt;
        use orchard_flow::{Access, Routes, Start, Version};
        let access = vec![Access { named: true, helper: Helper::Ramdisk, versions: vec![(Version(1, 0, 0), Some(Version(10, 2, 1)))] }];
        let phone = Device { arm: true, os: OsVersion::Unknown, routes: Routes { access, boot: vec![Start::Ibss], kdfu: false, from_dfu: false }, ..device() };
        let mut flow = flow(State::Found { device: phone.clone(), mode: UsbMode::PwnedDfu, confirm_skip: false, restart: false });
        flow.at = Some((phone.id.clone(), UsbMode::PwnedDfu));
        flow.options = orchard_flow::Options { only_room: true, wait_for_start: true, recommend_named: true, ..Default::default() };
        flow.release = None;
        let mut room = Program { ends: EndsAt::Room, ..program(App::Installer) };
        room.answers.access = Some(Helper::Ramdisk);
        room.answers.split = Some(Some(0));
        let step = view(&flow, &room, &Local::default());
        assert!(step.end.is_none() && step.send.last() == Some(&Event::Continue), "{step:?}");
    }

    /// Running iOS, such a board is asked how it starts, as in every command:
    /// kDFU goes on to the way to make room, DFU mode waits for the board.
    /// An iOS that can't be resized is refused with no question before it.
    #[test]
    fn a_resize_asks_how_a_32_bit_board_starts_where_it_can_be_resized() {
        use super::super::flow_view::EndsAt;
        use orchard_flow::{Access, Options, Routes, Start, Version};
        let access = vec![Access { named: true, helper: Helper::Ramdisk, versions: vec![(Version(1, 0, 0), Some(Version(10, 2, 1)))] }];
        let at = |version, kloader| {
            let phone = Device { arm: true, os: OsVersion::Exact(version), routes: Routes { access: access.clone(), boot: vec![Start::Ibss], kdfu: true, from_dfu: false }, ..device() };
            let mut flow = flow(State::Found { device: phone.clone(), mode: UsbMode::Normal, confirm_skip: false, restart: false });
            flow.at = Some((phone.id.clone(), UsbMode::Normal));
            flow.options = Options { only_room: true, wait_for_start: true, recommend_named: true, kloader, ..Default::default() };
            flow.release = None;
            flow
        };
        let room = Program { ends: EndsAt::Room, ..program(App::Installer) };
        let flow = at(Version(9, 3, 5), true);
        let step = view(&flow, &room, &Local::default());
        assert!(matches!(&step.ask, Ask::Select { title, on: 1, .. } if title == "How to start it"), "{step:?}");
        let local = super::super::step_dfu::act(&Cx { flow: &flow, program: &room, local: &Local::default() }, &step, Answer::Row(1)).local.expect("kDFU");
        assert_ne!(view(&flow, &room, &local).id, StepId::StartWay, "asked once");
        let sent = super::super::step_dfu::act(&Cx { flow: &flow, program: &room, local: &Local::default() }, &step, Answer::Row(0)).send;
        assert!(matches!(&sent[..], [Event::SetOptions(Options { kloader: false, .. })]), "{sent:?}");
        for asks_nothing in [at(Version(9, 3, 5), false), at(Version(10, 3, 4), true)] {
            assert_ne!(view(&asks_nothing, &room, &Local::default()).id, StepId::StartWay);
        }
    }

    #[test]
    fn what_is_usually_there_at_once_is_said_late() {
        let mut flow = found(UsbMode::Normal);
        flow.release = None;
        let step = view(&flow, &program(App::Installer), &Local::default());
        assert!(step.late && step.live == Some(super::super::flow_view::Live::Now("Reading the release".into())), "{step:?}");
    }
}
