//! `orchard launch`: the device as it was found, the start of what is
//! installed, the choice of a system where the flow asks, and the short
//! end with how to get in over USB.
use super::flow_view::{Act, Answer, Ask, Close, Cx, End, Live, Local, Step, StepId, What};
use super::step_device::leave;
use orchard_flow::rules::{self, Next};
use orchard_flow::{App, Device, Event, State};

/// The launcher's Found: it goes on by itself where there is one way.
pub fn found(cx: &Cx) -> Step {
    let flow = cx.flow;
    let State::Found { device, mode, restart, .. } = &flow.state else { unreachable!("a Found step") };
    let view = rules::found(App::Launcher, &flow.options, device, *mode, *restart);
    let starting = cx.says("Starting your iPad");
    // From DFU mode it starts at once; from its own system the round's
    // question comes first.
    let found = |key: &str| match mode {
        orchard_flow::UsbMode::Normal | orchard_flow::UsbMode::Installed => Step::new(StepId::Wait, key),
        // The flow goes on from here at once: a line that turns only
        // where that takes, none that flashes before the steps.
        _ => {
            let mut step = Step::waiting(key, starting.clone());
            step.late = true;
            step
        }
    };
    if let Some(step) = super::step_dfu::start_way(cx) {
        return step;
    }
    if let Some(event) = flow.unasked(cx.program.app) {
        return found("launch goes on").sends([event]);
    }
    if view.can_continue {
        return found("launch found").sends([Event::Continue]);
    }
    let waits = Step::waiting(format!("launch waits {mode:?}"), cx.says("Waiting for it to start iPadOS")).for_device();
    match view.next {
        // What runs there is the system that would be started.
        Next::LinuxRunning => {
            let name = flow.runs.clone().unwrap_or_else(|| "Linux".into());
            Step::ends(End::Done(Close { says: format!("{name} is running."), commands: sign_in(cx), ..Close::default() }))
        }
        _ if view.board_notice => waits
            .notice("board", cx.says("Your iPad starts Linux through usbliter8: you need an RP2350 board with it, between your iPad and this computer."))
            .notice("restart first", cx.says(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(device.sequence)))),
        _ => waits.notice("restart first", cx.says(&format!("Restart your iPad first: {}.", orchard_flow::restart_steps(device.sequence)))),
    }
}

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    match &flow.state {
        State::Launching { .. } => {
            let mut step = Step::waiting("launching", cx.says("Starting your iPad"));
            if let Some(asset) = flow.start_waits_for().filter(|_| !flow.boot_stalled) {
                step.live = Some(Live::Fetching(asset.downloading(), asset));
            }
            step
        }
        State::ChooseEntry { entries, selected, .. } => {
            let labels = super::install::entry_labels(entries);
            // The one the flags name is started, and no other.
            if let Some(wanted) = &cx.program.answers.entry {
                let named = entries.iter().zip(&labels).position(|(entry, label)| entry.id == *wanted || entry.title.eq_ignore_ascii_case(wanted) || label.eq_ignore_ascii_case(wanted));
                return match named {
                    Some(at) => Step::waiting("entry named", format!("Starting {}", labels[at])).sends([Event::SelectEntry(at), Event::Continue]),
                    None => Step::fails(orchard_cache::Error::new(orchard_cache::Code::NotFound, format!("no entry {wanted} is installed")).hint(format!("There are: {}", entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>().join(", ")))),
                };
            }
            let rows = super::install::entry_rows(entries);
            Step::new(StepId::Entry, "entry").ask(Ask::Select { title: "System".into(), rows, on: *selected })
        }
        State::NothingInstalled { .. } => {
            let title = cx.says("Nothing is installed on your iPad");
            if !flow.asks_system {
                return Step::ends(End::Left(title));
            }
            let rows = vec![("Install a system".to_owned(), String::new()), ("Leave".to_owned(), String::new())];
            Step::new(StepId::NothingInstalled, "nothing installed").ask(Ask::Select { title, rows, on: 0 })
        }
        _ => unreachable!("a launcher's state"),
    }
}

/// How to sign in, where this computer can: `orchard shell` takes the
/// user and the key an install of its own left it. Without them the line
/// would lead nowhere, and is left out.
fn sign_in(cx: &Cx) -> Vec<(&'static str, String)> {
    cx.program.answers.signs_in.then(|| ("Sign in", "orchard shell".to_owned())).into_iter().collect()
}

/// The entry was handed over: the short end.
pub fn started(cx: &Cx, device: &Device, title: &str) -> Step {
    let flow = cx.flow;
    if !flow.entry_started {
        return Step::waiting("entry starts", format!("Starting {title}"));
    }
    // Handed over: what it does from here launch doesn't know. `orchard
    // shell` signs in as the user this computer's install remembered.
    let mut step = Step::ends(End::Done(Close {
        says: if flow.picker { String::new() } else { format!("Started {title}.") },
        commands: sign_in(cx),
        ..Close::default()
    }));
    if flow.picker {
        step.said.push(super::flow_view::Said { key: "started".into(), what: What::Achieved(cx.says("Choose the system on your iPad")) });
    }
    let _ = device;
    step
}

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    match (step.id, answer) {
        (StepId::Entry, Answer::Moved(i)) => Act::send([Event::SelectEntry(i)]),
        (StepId::Entry, Answer::Row(i)) => Act::send([Event::SelectEntry(i), Event::Continue]),
        (StepId::NothingInstalled, Answer::Row(0)) => Act::send([Event::Install]).with(Local { installs: true, ..cx.local.clone() }),
        (StepId::NothingInstalled, _) => Act::left(),
        (_, Answer::Left) => leave(cx),
        _ => Act::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::flow_view::tests::{device, flow, program};
    use super::super::flow_view::{view, Answers, Program};
    use super::*;
    use orchard_flow::{Entry, UsbMode};

    fn entries() -> Vec<Entry> {
        let entry = |id: &str, title: &str, kernel: &str| Entry { id: id.into(), title: title.into(), kernel: kernel.into(), default: id == "a" };
        vec![entry("a", "Omarchy A", "6.12.4"), entry("b", "Debian", "6.1.119")]
    }

    #[test]
    fn a_device_in_its_own_system_goes_on_to_the_rounds_question() {
        let mut found = flow(State::Found { device: device(), mode: UsbMode::Normal, confirm_skip: false, restart: false });
        found.at = Some((device().id, UsbMode::Normal));
        let step = view(&found, &program(App::Launcher), &Local::default());
        assert_eq!((step.ask, step.send), (Ask::Nothing, vec![Event::Continue]));
    }

    #[test]
    fn the_system_is_asked_only_where_the_flow_asks() {
        let choose = flow(State::ChooseEntry { device: device(), entries: entries(), selected: 0 });
        let step = view(&choose, &program(App::Launcher), &Local::default());
        assert!(matches!(&step.ask, Ask::Select { title, rows, on: 0 } if title == "System" && rows[1] == ("Debian".into(), "6.1.119".into())), "{step:?}");
        let cx = Cx { flow: &choose, program: &program(App::Launcher), local: &Local::default() };
        assert_eq!(act(&cx, &step, Answer::Row(1)).send, [Event::SelectEntry(1), Event::Continue]);
        // Two of a name: told apart by the kernel beside them, said once.
        let mut two = entries();
        two[1] = orchard_flow::Entry { id: "omarchy-a-2".into(), title: two[0].title.clone(), kernel: "6.12.3".into(), default: false };
        let twice = flow(State::ChooseEntry { device: device(), entries: two.clone(), selected: 0 });
        let Ask::Select { rows, .. } = view(&twice, &program(App::Launcher), &Local::default()).ask else { panic!() };
        assert_eq!((rows[0].0.as_str(), rows[1].0.as_str(), rows[1].1.as_str()), (two[0].title.as_str(), two[0].title.as_str(), "6.12.3"));
        assert_ne!(rows[0].1, rows[1].1);
        // --entry starts the one it names, and says so where there is none.
        let named = |entry: &str| Program { answers: Answers { entry: Some(entry.into()), ..Default::default() }, ..program(App::Launcher) };
        assert_eq!(view(&choose, &named("debian"), &Local::default()).send, [Event::SelectEntry(1), Event::Continue]);
        assert!(matches!(view(&choose, &named("fedora"), &Local::default()).end, Some(End::Failed(e)) if e.message == "no entry fedora is installed"));
    }

    #[test]
    fn nothing_installed_offers_an_install_in_the_same_run() {
        let mut nothing = flow(State::NothingInstalled { device: device() });
        nothing.asks_system = true;
        let step = view(&nothing, &program(App::Launcher), &Local::default());
        assert!(matches!(&step.ask, Ask::Select { title, rows, .. } if title == "Nothing is installed on your iPad" && rows[0].0 == "Install a system"), "{step:?}");
        let cx = Cx { flow: &nothing, program: &program(App::Launcher), local: &Local::default() };
        let installs = act(&cx, &step, Answer::Row(0));
        assert_eq!(installs.send, [Event::Install]);
        // From there on the steps are the install's.
        let local = installs.local.expect("it installs");
        let mut found = flow(State::Found { device: device(), mode: UsbMode::Dfu, confirm_skip: false, restart: false });
        found.options.settles_storage = true;
        found.app = Some(App::Installer);
        found.at = Some((device().id, UsbMode::Dfu));
        assert_eq!(view(&found, &program(App::Launcher), &local).id, StepId::Wish);
        // Where the flow can't ask for a system, the run ends there.
        nothing.asks_system = false;
        assert!(matches!(view(&nothing, &program(App::Launcher), &Local::default()).end, Some(End::Left(_))));
    }

    #[test]
    fn a_start_ends_with_two_lines() {
        let mut started = flow(State::Starting { device: device(), title: "Omarchy A".into() });
        let step = view(&started, &program(App::Launcher), &Local::default());
        assert!(step.end.is_none() && step.live == Some(Live::Now("Starting Omarchy A".into())));
        started.entry_started = true;
        let step = view(&started, &program(App::Launcher), &Local::default());
        let Some(End::Done(close)) = &step.end else { panic!("{step:?}") };
        // Two lines, nothing to fill in: launch hands over and doesn't
        // know what the system does from there.
        assert_eq!((close.says.as_str(), close.note.as_str()), ("Started Omarchy A.", ""));
        assert!(close.commands.is_empty(), "{:?}", close.commands);
        // Where this computer has the user and the key of an install.
        let known = Program { answers: Answers { signs_in: true, ..Default::default() }, ..program(App::Launcher) };
        let Some(End::Done(close)) = view(&started, &known, &Local::default()).end else { panic!() };
        assert_eq!(close.commands, [("Sign in", "orchard shell".to_owned())]);
        assert!(!step.said.iter().any(|said| matches!(said.what, What::Achieved(_))), "{:?}", step.said);
    }
}
