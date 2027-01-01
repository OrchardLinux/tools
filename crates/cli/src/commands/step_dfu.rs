//! A round into DFU mode as the flow has it: which way, the one list of
//! what to do with its lit row counting down, a try that failed, the
//! running Linux that wants its password first; and the other ways a
//! device gets to where it starts from (kDFU from its own iOS, the
//! person's board, a boot ROM's download mode).
use super::dfu_steps::{by_hand, rows};
use super::flow_view::{Act, Answer, Ask, Cx, Local, Row, Step, StepId};
use super::prompts::RECOMMENDED;
use super::step_device::leave;
use orchard_cache::{Code, Error};
use orchard_flow::recovery::{self, Part, Phase, Way};
use orchard_flow::{Again, Event, Options, Sequence, State, UsbMode};

pub const TITLE: &str = "DFU mode";
const REACHED: &str = "Ready, let go of the buttons";
const RESTARTING: &str = "Restarting into recovery";
/// How often iOS's root password is asked for.
const PASSWORDS: u32 = 3;

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    match &flow.state {
        State::Restarting { slow, .. } => {
            let step = Step::waiting(format!("restarting {slow}"), cx.says("Starting iPadOS")).for_device();
            match *slow && cx.device().is_some_and(|d| !d.model.is_apple_tv()) {
                true => step.notice("slow", cx.says("Your iPad hasn't answered yet. If it shows the Lock Screen, unlock it.")),
                false => step,
            }
        }
        State::WaitPwned { device, failed, restarting, .. } => {
            let now = match (device.routes.kdfu && flow.options.kloader, *restarting) {
                (true, _) => "Put your iPad in kDFU mode",
                (_, true) => "Your iPad restarts first, then use your board",
                (_, false) => "Put your iPad in pwned DFU mode with your board",
            };
            let step = Step::waiting("pwned", cx.says(now)).for_device();
            match *failed > 0 {
                true => step.notice(&format!("pwned failed {failed}"), cx.says("That didn't work: your iPad started iPadOS again. Try again with your board.")),
                false => step,
            }
        }
        State::EnteringKdfu { left: gone, problem, .. } => match problem {
            Some(why) => {
                let rows = vec![("Try again".to_owned(), format!("with {} running", cx.os())), ("Leave".to_owned(), String::new())];
                Step::new(StepId::KdfuFailed, "kdfu failed").notice(&format!("kdfu {why}"), why.clone()).ask(Ask::Select { title: "It didn't get into kDFU mode".into(), rows, on: 0 })
            }
            None if *gone => Step::waiting("kdfu gone", "Waiting for it in kDFU mode, up to 10 minutes"),
            None if flow.start_log.last().is_some_and(|line| line == orchard_runtime::kloader::SSH_WAITING) => Step::waiting("kdfu ssh", orchard_runtime::kloader::SSH_WAITING),
            None => Step::waiting("kdfu", "Starting kloader"),
        },
        State::KdfuPassword { problem, .. } => {
            if cx.local.passwords >= PASSWORDS {
                return Step::fails(Error::new(Code::NeedsInput, "iOS turned the root password down").hint("Give it with --ios-password-file FILE, or add Orchard's key to root's authorized_keys."));
            }
            // Asked anew when the last one was refused, not while one is on its way.
            let step = Step::new(StepId::KdfuPassword, format!("kdfu password {problem:?}")).ask(Ask::Line { title: "Root password of iOS".into(), secret: true, problem: None, stays: false, busy: false });
            match problem {
                Some(why) => step.notice(&format!("kdfu password {why}"), why.clone()),
                None => step,
            }
        }
        State::DownloadSteps { device } => {
            // Where the system goes is known before the case is opened.
            if let Some(step) = super::step_found::whole(cx) {
                return step;
            }
            let steps = recovery::download_rows(device.model).into_iter().map(|(parts, _)| Row { text: words(&parts, true), secs: 0 }).collect();
            let mut step = Step::new(StepId::Download, "download").now(cx.says("Starting your iPad")).for_device();
            if let Some((title, body)) = orchard_flow::download_notice(device.model) {
                step = step.notice("download", format!("**{title}**\n{body}"));
            }
            step.passed = Some("Ready".into());
            step.ask(Ask::Steps { title: orchard_flow::download_title(device), rows: steps, at: None, done: 0., note: None, enter: false, numbered: true })
        }
        _ => round(cx),
    }
}

/// How a device that has both ways is started, asked before it leaves its
/// own system. Not with --yes or in a script: kDFU, as without a question.
/// (`--no-kloader` is DFU mode, and the flow asks nothing then.) The lit row
/// is the one that needs nothing more than the cable: kDFU where DFU mode
/// takes a board of the person's.
pub fn start_way(cx: &Cx) -> Option<Step> {
    if !cx.flow.asks_start_way(cx.program.app) || cx.local.kdfu || cx.yes() || cx.program.answers.script {
        return None;
    }
    let rows = vec![("DFU mode".to_owned(), String::new()), ("kDFU".to_owned(), "needs a jailbreak".to_owned())];
    let on = usize::from(!cx.device().is_some_and(|d| d.routes.from_dfu));
    Some(Step::new(StepId::StartWay, "start way").ask(Ask::Select { title: "How to start it".into(), rows, on }))
}

/// The words of a step: its buttons in bold where the list is plain text.
fn words(parts: &[Part], bold: bool) -> String {
    parts
        .iter()
        .map(|part| match part {
            Part::Text(text) => text.replace("this window", "this"),
            Part::Button(name) if bold => format!("**{name}**"),
            Part::Button(name) => (*name).to_owned(),
            Part::Start => String::new(),
        })
        .collect()
}

/// What a guided run says under its list.
fn note(cx: &Cx, run: &recovery::Run) -> Option<String> {
    let cable = run.way() == Way::Cable;
    if run.phase == Phase::Waiting {
        return Some(cx.says(if cable { "That didn't work. Your iPad is restarting, which can take up to a minute." } else { "That didn't work. Let go of all buttons. Your iPad is restarting, which can take up to a minute." }));
    }
    let Phase::Ready { again, problem } = &run.phase else { return None };
    match problem {
        Some(why) => {
            let mut text = cx.says(why);
            if let Some(first) = text.get(..1) {
                text = first.to_uppercase() + &text[1..];
            }
            Some(text)
        }
        None if *again && cable => Some(cx.says("That didn't work. Your iPad is in recovery mode again. Press Enter to try again.")),
        None if *again => Some(cx.says("That didn't work. Your iPad is in recovery mode again. Start holding as soon as step 3 lights up.")),
        None => None,
    }
}

/// The rows as the device's own words have them.
fn for_device(cx: &Cx, rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter().map(|row| Row { text: cx.says(&row.text), ..row }).collect()
}

fn round(cx: &Cx) -> Step {
    let flow = cx.flow;
    let State::DfuAgain { device, why, seen, recovery, again, awaits_start, by_hand: hand, started } = &flow.state else { unreachable!("a round") };
    let name = flow.runs.clone().unwrap_or_else(|| "Linux".into());
    let sequence = device.sequence;
    let reached = if recovery::way(sequence) == Way::Cable { "Ready" } else { REACHED };
    // The running Linux wants its user's password before it restarts.
    if let Some(asked) = &flow.linux_password {
        let title = match &asked.user {
            Some(user) => format!("Password for {user} on {name}"),
            None => format!("Password on {name}"),
        };
        // The running Linux checks it: that turns, with the line typed
        // closed above it. One that isn't taken is asked again, with why.
        if asked.busy {
            return Step::waiting("linux password checks", "Checking the password");
        }
        return Step::new(StepId::LinuxPassword, "linux password").ask(Ask::Line { title, secret: true, problem: asked.problem.clone(), stays: true, busy: false });
    }
    // Through recovery mode: the flow restarts the device and lights the rows.
    if let Some(run) = recovery {
        let at = match run.phase {
            Phase::Ready { .. } => Some(0),
            // It didn't come: nothing to hold, the note says so.
            Phase::Waiting => None,
            _ => run.row(),
        };
        let done = recovery::countdown(run, cx.local.seconds).map_or(0., |(_, done)| done);
        let ready = matches!(run.phase, Phase::Ready { .. });
        let mut step = Step::new(StepId::DfuList, "dfu guided").ask(Ask::Steps { title: TITLE.into(), rows: for_device(cx, rows(recovery::rows(sequence))), at, done, note: note(cx, run), enter: ready, numbered: false });
        (step.waits, step.passed, step.clock) = (ready, Some(reached.into()), Some(format!("{:?}", run.phase)));
        return step;
    }
    // A start that didn't work, and why: said before what comes of it.
    let failed = flow.start_problem.is_some() && matches!(why, Again::Retry | Again::RetryPrepare);
    // Named as its running line named it: the device, or what the helper's
    // start starts (the ramdisk, the device's own system).
    let didnt = if *why == Again::Retry { cx.says("Starting your iPad didn't work") } else { format!("{} didn't work", super::step_helper::starting(cx)) };
    // Said once: not again where its question was asked and answered.
    let why_not = flow.start_problem.clone().filter(|_| failed && !cx.local.retried).map(|problem| (format!("start failed {problem}"), format!("{didnt}: {problem}")));
    // The buttons alone, counted down by the flow.
    if *hand {
        let cord = sequence == Sequence::Cable || flow.power_cord;
        let counted = flow.hand.unwrap_or_default();
        if counted.again && !counted.running() {
            return Step::new(StepId::DfuFailed, "dfu hand failed").ask(Ask::Failed { why: cx.says("Your iPad isn't in DFU mode.") });
        }
        let list = for_device(cx, if cord { rows(recovery::power_cord_rows()) } else { by_hand(sequence) });
        let done = counted.countdown(sequence, cx.local.seconds).map_or(0., |(_, done)| done);
        let mut step = Step::new(StepId::DfuList, "dfu buttons").ask(Ask::Steps { title: TITLE.into(), rows: list, at: (!cord).then_some(counted.row), done, note: None, enter: flow.hand_waits(), numbered: false });
        (step.waits, step.passed, step.clock) = (!counted.running(), Some(if cord { "Ready" } else { REACHED }.into()), Some(format!("hand {}", counted.row)));
        // The restart went out and it stayed up: the buttons from here.
        if flow.linux_stayed {
            step = step.notice("linux stayed", format!("{name} didn't restart."));
        }
        // Their run after a start that failed: first that it did.
        if let Some((key, text)) = &why_not {
            step = step.notice(key, text.clone());
        }
        if let Some(refusal) = flow.linux_refusal {
            step = step.notice("linux refused", orchard_flow::linux_refusal_text(refusal, &name));
        }
        return step;
    }
    // A start that didn't work: once more, or not.
    if failed && !cx.local.retried {
        let title = didnt;
        let rows = vec![("Try again".to_owned(), "DFU mode once more".to_owned()), ("Leave".to_owned(), String::new())];
        return Step::new(StepId::StartFailed, "start failed").ask(Ask::Select { title, rows, on: 0 });
    }
    let buttons = Options { skip_recovery: true, ..flow.options.clone() };
    let runs = matches!(seen, Some(UsbMode::Normal | UsbMode::Installed));
    match seen {
        // Still there after a start that didn't work: Start tries again
        // where the flow takes it from this mode. Where it doesn't, nothing
        // would be started: the buttons' steps, as from anywhere else.
        Some(UsbMode::Dfu | UsbMode::PwnedDfu) if !failed || flow.tries_again(cx.program.app) => {
            let step = Step::waiting("dfu there", cx.says("Starting your iPad"));
            if failed { step.sends([Event::Continue]) } else { step }
        }
        // Left in pwned DFU mode where no start is taken from it: the
        // buttons lead out, so their steps are shown, and the round is
        // theirs once the device has left this mode.
        Some(UsbMode::Dfu | UsbMode::PwnedDfu) => {
            let cord = sequence == Sequence::Cable || flow.power_cord;
            let list = for_device(cx, if cord { rows(recovery::power_cord_rows()) } else { by_hand(sequence) });
            let mut step = Step::new(StepId::DfuList, "dfu buttons there").ask(Ask::Steps { title: TITLE.into(), rows: list, at: None, done: 0., note: None, enter: false, numbered: false });
            (step.waits, step.passed) = (true, Some(if cord { "Ready" } else { REACHED }.into()));
            step.sends([Event::SetOptions(buttons)])
        }
        // Tried again with the device away: the buttons bring it. (Back in
        // its own system, the way is asked as ever, below.)
        _ if failed && !(runs && *awaits_start) => Step::waiting("dfu retries away", cx.says("Waiting for your iPad")).sends([Event::SetOptions(buttons)]),
        Some(UsbMode::Normal | UsbMode::Installed) if *awaits_start => {
            // The try missed. Where there are two ways, that is said once
            // and the way is asked again, below; with one way (a cable, a
            // remote) or nobody to ask, Enter tries again.
            let asks_way = recovery::way(sequence) == Way::Buttons && *seen == Some(UsbMode::Normal) && !cx.yes() && !cx.program.answers.script && *why != Again::Split;
            let missed = if *seen == Some(UsbMode::Normal) { "Your iPad started iPadOS again." } else { "Your iPad started again." };
            if *again && !asks_way {
                return Step::new(StepId::DfuFailed, "dfu back").ask(Ask::Failed { why: cx.says(missed) });
            }
            if *again && flow.enter_problem.is_none() {
                let rows = vec![(format!("Through recovery{RECOMMENDED}"), "guided".to_owned()), ("Buttons only".to_owned(), "by hand".to_owned())];
                let on = usize::from(flow.last_by_hand);
                return Step::new(StepId::DfuWay, "dfu way again").notice("dfu missed", cx.says(&format!("That didn't work. {missed}"))).ask(Ask::Select { title: "How to enter DFU mode".into(), rows, on });
            }
            if flow.enter_problem.is_some() {
                // The restart didn't go out.
                return match seen {
                    Some(UsbMode::Installed) => {
                        let rows = vec![("Try again".to_owned(), "unplug the cable, wait 5 seconds, plug it back in".to_owned()), ("Buttons only".to_owned(), "by hand".to_owned())];
                        Step::new(StepId::LinuxSilent, "linux silent").ask(Ask::Select { title: format!("{name} doesn't answer over USB"), rows, on: 0 })
                    }
                    _ => {
                        let step = Step::waiting("dfu locked", cx.says("Waiting for your iPad")).for_device();
                        if !device.model.is_apple_tv() && !device.model.download_mode() { step.notice("trust", cx.says("Unlock your iPad and tap **Trust**.")) } else { step }
                    }
                };
            }
            // Out of the install system for the split: the buttons took it
            // there, and take it on.
            if *why == Again::Split {
                return Step::waiting("dfu split", cx.says("Waiting for your iPad")).sends([Event::SetOptions(buttons), Event::Continue]);
            }
            // Nobody to ask or to press Enter: DFU mode by hand is taken.
            if cx.program.answers.script {
                return Step::waiting("dfu script", "Put it into DFU mode now").for_device();
            }
            match recovery::way(sequence) {
                // Its remote's own steps restart it, and it has no recovery screen.
                Way::Remote => Step::waiting("dfu remote", cx.says("Waiting for your iPad")).sends([Event::SetOptions(buttons), Event::Continue]),
                Way::Cable => Step::waiting("dfu cable", RESTARTING).sends([Event::Continue]),
                Way::Buttons if cx.yes() => Step::waiting("dfu way yes", RESTARTING).answered("dfu way", "How to enter DFU mode", "Through recovery").sends([Event::Continue]),
                Way::Buttons => {
                    let rows = vec![(format!("Through recovery{RECOMMENDED}"), "guided".to_owned()), ("Buttons only".to_owned(), "by hand".to_owned())];
                    Step::new(StepId::DfuWay, "dfu way").ask(Ask::Select { title: "How to enter DFU mode".into(), rows, on: usize::from(flow.last_by_hand) })
                }
            }
        }
        Some(UsbMode::Installed) if *started => Step::waiting("dfu reaching", format!("Reaching {name}")),
        Some(UsbMode::Normal | UsbMode::Recovery) | None if *started => Step::waiting("dfu restarting", RESTARTING).for_device(),
        // What it runs now is the person's to leave: the round goes on
        // once its own system is up.
        Some(mode) if orchard_flow::rules::user_restarts(*mode) => Step::waiting("dfu from there", cx.says("Waiting for it to start iPadOS"))
            .for_device()
            .notice("restart first", cx.says(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(sequence)))),
        _ => Step::waiting("dfu away", cx.says("Waiting for your iPad")).for_device(),
    }
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let flow = cx.flow;
    let buttons = || Event::SetOptions(Options { skip_recovery: true, ..flow.options.clone() });
    match (step.id, answer) {
        (StepId::StartWay, Answer::Row(0)) => Act::send([Event::SetOptions(Options { kloader: false, ..flow.options.clone() })]),
        (StepId::StartWay, Answer::Row(_)) => Act::local(Local { kdfu: true, ..cx.local.clone() }),
        // Through recovery, also after the buttons were the way before.
        (StepId::DfuWay, Answer::Row(0)) if flow.options.skip_recovery => Act::send([Event::SetOptions(Options { skip_recovery: false, ..flow.options.clone() }), Event::Continue]),
        (StepId::DfuWay, Answer::Row(0)) => Act::send([Event::Continue]),
        (StepId::DfuWay, Answer::Row(_)) => Act::send([buttons(), Event::Continue]),
        (StepId::DfuList, Answer::Enter) => Act::send([Event::Continue]),
        (StepId::DfuList, Answer::Left) => match flow.state.recovery() {
            // While the buttons are held: back to its start, no word said.
            Some(run) if run.stoppable() => Act::send([Event::Cancel]),
            Some(run) if run.phase.running() => Act::default(),
            _ => leave(cx),
        },
        (StepId::DfuFailed, Answer::Enter) => Act::send([Event::Continue]),
        (StepId::LinuxPassword, Answer::Typed(password)) => Act::send([Event::EditLinuxPassword(password.into()), Event::Continue]),
        (StepId::LinuxSilent, Answer::Row(0)) => Act::send([Event::Continue]),
        (StepId::LinuxSilent, Answer::Row(_)) => Act::send([buttons(), Event::Continue]),
        (StepId::StartFailed, Answer::Row(0)) => Act::local(Local { retried: true, ..cx.local.clone() }),
        (StepId::StartFailed, _) => leave(cx),
        (StepId::KdfuPassword, Answer::Typed(password)) => Act::send([Event::EditIosPassword(password.into()), Event::Continue]).with(Local { passwords: cx.local.passwords + 1, ..cx.local.clone() }),
        (StepId::KdfuFailed, Answer::Row(0)) => Act::send([Event::Retry]),
        (StepId::KdfuFailed, _) => leave(cx),
        (_, Answer::Left) => leave(cx),
        _ => Act::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::flow_view::tests::{device, flow, program};
    use super::super::flow_view::{view, Answers, Program};
    use super::*;
    use orchard_flow::recovery::Hand;
    use orchard_flow::App;

    fn round(seen: Option<UsbMode>, awaits_start: bool, by_hand: bool) -> orchard_flow::Flow {
        let mut flow = flow(State::DfuAgain { device: device(), why: Again::Install, seen, recovery: None, again: false, awaits_start, by_hand, started: false });
        flow.at = seen.map(|mode| (device().id, mode));
        flow
    }

    #[test]
    fn the_way_is_asked_where_there_are_two_and_yes_takes_recovery() {
        let flow = round(Some(UsbMode::Normal), true, false);
        let step = view(&flow, &program(App::Installer), &Local::default());
        assert!(matches!(&step.ask, Ask::Select { title, rows, .. } if title == "How to enter DFU mode" && rows[0].0 == "Through recovery (recommended)" && rows[1] == ("Buttons only".into(), "by hand".into())), "{step:?}");
        let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
        assert_eq!(act(&cx, &step, Answer::Row(0)).send, [Event::Continue]);
        assert!(matches!(&act(&cx, &step, Answer::Row(1)).send[..], [Event::SetOptions(options), Event::Continue] if options.skip_recovery));
        // --yes never asks, and never restarts it without the steps' Enter.
        let yes = Program { answers: Answers { yes: true, ..Default::default() }, ..program(App::Installer) };
        let step = view(&flow, &yes, &Local::default());
        assert_eq!((step.ask, step.send), (Ask::Nothing, vec![Event::Continue]));
    }

    #[test]
    fn the_buttons_alone_count_as_the_flow_says() {
        let mut flow = round(Some(UsbMode::Normal), false, true);
        let step = view(&flow, &program(App::Installer), &Local::default());
        let Ask::Steps { rows, at, enter, .. } = &step.ask else { panic!("{step:?}") };
        assert_eq!((rows[0].text.as_str(), rows[2].text.as_str(), rows[2].secs, *at, *enter), ("Press Enter to start", "Hold Home and Power", 10, Some(0), true));
        flow.hand = Some(Hand { row: 2, again: false });
        let step = view(&flow, &program(App::Installer), &Local { seconds: 5., ..Local::default() });
        assert!(matches!(&step.ask, Ask::Steps { at: Some(2), done, enter: false, .. } if (*done - 0.5).abs() < 0.01), "{step:?}");
        // The last row waited in vain.
        flow.hand = Some(Hand { row: 0, again: true });
        let step = view(&flow, &program(App::Installer), &Local::default());
        assert_eq!(step.ask, Ask::Failed { why: "Your iPad isn't in DFU mode.".into() });
    }

    #[test]
    fn a_start_that_failed_asks_once_and_then_the_way_as_ever() {
        let mut flow = round(Some(UsbMode::Normal), true, false);
        flow.state = State::DfuAgain { device: device(), why: Again::Retry, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false };
        flow.start_problem = Some("it restarted normally instead".into());
        let step = view(&flow, &program(App::Installer), &Local::default());
        assert!(matches!(&step.ask, Ask::Select { title, rows, .. } if title == "Starting your iPad didn't work" && rows[0] == ("Try again".into(), "DFU mode once more".into())), "{step:?}");
        let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
        let tried = act(&cx, &step, Answer::Row(0)).local.expect("remembered");
        // Back in iPadOS: which way is asked, not the buttons taken unasked.
        let step = view(&flow, &program(App::Installer), &tried);
        assert!(matches!(&step.ask, Ask::Select { title, rows, on: 0 } if title == "How to enter DFU mode" && rows.len() == 2) && step.send.is_empty(), "{step:?}");
    }

    /// A try that missed (the buttons weren't held in time, iPadOS started
    /// again) is said once, and the way is asked again at once with the one
    /// taken last lit; either row takes effect. One way only: Enter.
    #[test]
    fn a_missed_try_asks_the_way_again_with_the_last_one_lit() {
        let missed = |by_hand: bool| {
            let mut flow = round(Some(UsbMode::Normal), true, false);
            flow.state = State::DfuAgain { device: device(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: true, awaits_start: true, by_hand: false, started: false };
            flow.last_by_hand = by_hand;
            flow
        };
        for (by_hand, lit) in [(false, 0), (true, 1)] {
            let flow = missed(by_hand);
            let step = view(&flow, &program(App::Installer), &Local::default());
            let Ask::Select { title, rows, on } = &step.ask else { panic!("{step:?}") };
            assert_eq!((title.as_str(), rows.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), *on), ("How to enter DFU mode", vec!["Through recovery (recommended)", "Buttons only"], lit));
            let said: Vec<_> = step.notices.iter().map(|said| said.what.clone()).collect();
            assert_eq!(said, [super::super::flow_view::What::Warn("That didn't work. Your iPad started iPadOS again.".into())]);
            let cx = Cx { flow: &flow, program: &program(App::Installer), local: &Local::default() };
            assert_eq!(act(&cx, &step, Answer::Row(0)).send, [Event::Continue]);
            assert!(matches!(&act(&cx, &step, Answer::Row(1)).send[..], [Event::SetOptions(options), Event::Continue] if options.skip_recovery));
        }
        // The buttons' way still set on the screen: recovery clears it.
        let mut set = missed(true);
        set.options.skip_recovery = true;
        let step = view(&set, &program(App::Installer), &Local::default());
        let cx = Cx { flow: &set, program: &program(App::Installer), local: &Local::default() };
        assert!(matches!(&act(&cx, &step, Answer::Row(0)).send[..], [Event::SetOptions(options), Event::Continue] if !options.skip_recovery));
        // A device with one way (its cable) keeps "try again".
        let mut tv = missed(false);
        let cable = orchard_flow::Device { sequence: Sequence::Cable, model: orchard_flow::Model::AppleTvCable, ..device() };
        tv.state = State::DfuAgain { device: cable, why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: true, awaits_start: true, by_hand: false, started: false };
        assert!(matches!(view(&tv, &program(App::Installer), &Local::default()).ask, Ask::Failed { .. }));
    }

    #[test]
    fn a_failed_start_of_the_ramdisk_is_named_as_it_ran_and_said_once() {
        use orchard_flow::{Access, Helper, Version};
        let mut device = device();
        device.routes.access.insert(0, Access { named: true, helper: Helper::Ramdisk, versions: vec![(Version(12, 0, 0), None)] });
        let mut flow = round(None, false, false);
        flow.options.recommend_named = true;
        flow.ramdisk_through_pongo = Some(Vec::new());
        // As it ran.
        flow.state = State::WaitingForIpados { device: device.clone(), slow: false };
        flow.at = Some((device.id.clone(), UsbMode::Dfu));
        let (shown, local) = (program(App::Installer), Local::default());
        assert_eq!(super::super::step_helper::starting(&Cx { flow: &flow, program: &shown, local: &local }), "Starting the ramdisk");
        // Failed, the device off USB and then in DFU mode again.
        let failed = |seen| {
            let mut flow = flow.clone();
            flow.state = State::DfuAgain { device: device.clone(), why: Again::RetryPrepare, seen, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
            flow.at = seen.map(|mode| (device.id.clone(), mode));
            flow.start_problem = Some("the boot ROM did not run gaster's patch".into());
            flow.dfu_spent = Some(device.id.clone());
            flow
        };
        let (away, back) = (view(&failed(None), &program(App::Installer), &Local::default()), view(&failed(Some(UsbMode::Dfu)), &program(App::Installer), &Local::default()));
        for step in [&away, &back] {
            assert!(matches!(&step.ask, Ask::Select { title, rows, .. } if title == "Starting the ramdisk didn't work" && rows[0].0 == "Try again" && rows[1].0 == "Leave"), "{step:?}");
            assert!(step.send.is_empty() && !format!("{:?}", step.notices).contains("didn't work"), "{step:?}");
        }
        // The same question through the device's coming back.
        assert_eq!((away.id, away.key.as_str()), (back.id, back.key.as_str()));
        // Tried again with the buttons: it was said, and isn't again.
        let mut hand = failed(Some(UsbMode::Dfu));
        hand.state = State::DfuAgain { device: device.clone(), why: Again::RetryPrepare, seen: Some(UsbMode::Dfu), recovery: None, again: false, awaits_start: false, by_hand: true, started: false };
        hand.hand = Some(Hand { row: 0, again: false });
        let step = view(&hand, &program(App::Installer), &Local { retried: true, ..Local::default() });
        assert!(matches!(step.ask, Ask::Steps { .. }) && !format!("{:?}", step.notices).contains("gaster"), "{step:?}");
        // Where the buttons' steps are all there is (nothing was asked):
        // once there, with its name.
        let step = view(&hand, &program(App::Installer), &Local::default());
        let said: Vec<String> = step.notices.iter().map(|said| format!("{:?}", said.what)).filter(|said| said.contains("gaster")).collect();
        assert_eq!(said, [r#"Warn("Starting the ramdisk didn't work: the boot ROM did not run gaster's patch")"#], "{step:?}");
    }

    #[test]
    fn a_linux_that_wants_its_password_is_asked_and_stays_open() {
        let mut flow = round(Some(UsbMode::Installed), false, false);
        flow.runs = Some("Debian".into());
        flow.linux_password = Some(orchard_flow::LinuxPassword { user: Some("tablet".into()), problem: Some(orchard_flow::NOT_THE_PASSWORD.into()), ..Default::default() });
        let step = view(&flow, &program(App::Installer), &Local::default());
        assert_eq!(step.ask, Ask::Line { title: "Password for tablet on Debian".into(), secret: true, problem: Some("That's not the password".into()), stays: true, busy: false });
    }
}
