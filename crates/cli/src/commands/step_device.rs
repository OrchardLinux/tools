//! The device: waited for, picked among several, named in its own step;
//! and what stands in a run's way whatever its state (another program on
//! the device, other devices on USB, this computer's Allow, usbmuxd).
use super::flow_view::{short, Act, Answer, Ask, Cx, End, Said, Step, StepId, What};
use super::prompts::REPLUG;
use orchard_cache::{Code, Error};
use orchard_flow::{Event, OsVersion, SplitCheck, State, Stuck, UsbMode};
use orchard_runtime::disk_file::Clash;

/// What this computer asks about a device it hasn't seen in this mode.
pub const ALLOW: &str = "If your Mac asks to connect your iPad, click **Allow** each time.";
pub const ALLOWING: &str = "Waiting for you to click Allow";
const RESTORE: &str = "If your Mac asks to update or restore your iPad, click **Cancel**.";
const CONNECT: &str = "Connect your iPhone or iPad by USB";

pub fn step(cx: &Cx) -> Step {
    let flow = cx.flow;
    match &flow.state {
        State::Several { devices } => {
            let names: Vec<&str> = devices.iter().map(|seen| seen.device.name.as_str()).collect();
            // By its short name, unless two share it.
            let shown = |i: usize| {
                let brief = super::device_step::brief(names[i]);
                let alone = names.iter().filter(|name| super::device_step::brief(name) == brief).count() == 1;
                if alone { brief } else { names[i] }.to_owned()
            };
            let rows = devices.iter().enumerate().map(|(i, seen)| (shown(i), runs(cx, &seen.device, seen.mode))).collect();
            let ids: Vec<&str> = devices.iter().map(|seen| seen.device.id.0.as_str()).collect();
            Step::new(StepId::Device, format!("device {}", ids.join(" "))).ask(Ask::Select { title: "Device".into(), rows, on: 0 })
        }
        State::Unsupported { device, not_for } => Step::fails(match not_for {
            Some(not_for) => Error::new(Code::Unsupported, format!("{} isn't available for the {}", not_for.system, short(device))).hint(not_for.why.clone()),
            None => Error::new(Code::Unsupported, format!("{} isn't supported yet", short(device))),
        }),
        State::UsbAccessNeeded => {
            let said = "This computer needs to allow USB access for the device. Approving it asks for your password.";
            Step::waiting("usb access", "Waiting for USB access").notice("usb access", said).sends([Event::Continue])
        }
        _ => connect(cx),
    }
}

/// Nothing is connected: the wait for a device, and the boards USB shows
/// only once they are in their download mode.
fn connect(cx: &Cx) -> Step {
    let flow = cx.flow;
    let mut step = Step::new(StepId::Connect, "connect").for_device();
    // The board the flags name is one of them: its steps at once.
    // (Nothing of them is resized: a run that only makes room offers none.)
    let installs = cx.installer() && !flow.options.only_room;
    let named = cx.program.answers.board.as_ref().and_then(|board| flow.download_boards.iter().find(|d| d.board == *board));
    if let Some(board) = named.filter(|_| installs) {
        return step.now(CONNECT).sends([Event::DownloadSteps(board.board.clone())]);
    }
    if let Some(device) = &flow.restarting {
        return step.now(orchard_flow::for_model(device.model, "Restarting your iPad"));
    }
    if flow.in_use().is_some() {
        return step.now("Waiting for it to be free");
    }
    // The one picked among several is off USB: the run waits for it and
    // for no other, until another is chosen or the run is left.
    if let Some(device) = flow.awaits_chosen() {
        step.keys.push(('c', vec![Event::ChooseAgain]));
        return Step { key: format!("connect chosen {}", device.id.0), ..step }.now(format!("Waiting for your {} (c: choose another)", device.name));
    }
    match flow.download_boards.first().filter(|_| installs) {
        Some(board) => {
            step.keys.push(('f', vec![Event::DownloadSteps(board.board.clone())]));
            step.now(format!("{CONNECT} (f: {})", short(board)))
        }
        None => step.now(CONNECT),
    }
}

/// What a device runs, beside its name: "iPadOS 16.5", "Debian", "DFU".
fn runs(cx: &Cx, device: &orchard_flow::Device, mode: UsbMode) -> String {
    let os = orchard_flow::model_os(device.model);
    match mode {
        UsbMode::Normal => match device.os {
            OsVersion::Exact(version) => format!("{os} {version}"),
            _ => os.to_owned(),
        },
        UsbMode::Installed => cx.flow.runs.clone().unwrap_or_else(|| "Linux".into()),
        UsbMode::Install => "Linux".into(),
        UsbMode::Dfu | UsbMode::PwnedDfu => "DFU".into(),
        UsbMode::Recovery => "recovery mode".into(),
        UsbMode::Pongo => "Pongo".into(),
        UsbMode::M1n1 => "m1n1".into(),
    }
}

/// The device's own step, and what can stand in the way whatever the state.
pub fn around(cx: &Cx, step: &mut Step) {
    let flow = cx.flow;
    let several = matches!(flow.state, State::Several { .. });
    if let Some(device) = cx.device().filter(|_| !several) {
        let known = match cx.at() {
            // A Linux of ours says its name a moment after it is seen.
            Some(UsbMode::Installed) if flow.runs.is_none() && step.end.is_none() => None,
            Some(mode) => Some(runs(cx, device, mode)),
            // Named before USB shows it (a board's download mode), or off it.
            None => Some(String::new()),
        };
        // One whose own system the install replaces is its name alone.
        let alone = device.whole_device || orchard_flow::replaces_data(device.model);
        if let Some(runs) = known {
            let answer = if alone || runs.is_empty() { short(device).to_owned() } else { format!("{} · {runs}", short(device)) };
            // One that USB shows only in its download mode is named before it is seen.
            let key = if device.id.0.is_empty() || device.model.download_mode() { format!("device {}", device.board) } else { format!("device {}", device.id.0) };
            // Before everything else the step says.
            step.said.insert(0, Said { key, what: What::Answered("Device".into(), answer) });
        }
    }
    if step.end.is_some() {
        return;
    }
    let says = |text: &str| cx.says(text);
    // Finder offers to update or restore a device in recovery or DFU mode.
    let there = match &flow.state {
        // (A running Linux is reached first; it may ask for its password.)
        State::DfuAgain { recovery, by_hand, started, seen, .. } => recovery.is_some() || *by_hand || (*started && *seen != Some(UsbMode::Installed)) || matches!(seen, Some(UsbMode::Dfu | UsbMode::Recovery)),
        State::Found { mode, .. } => matches!(mode, UsbMode::Dfu | UsbMode::Recovery | UsbMode::PwnedDfu) && cx.device().is_some_and(|d| !d.model.download_mode() && d.model != orchard_flow::Model::Galaxy),
        _ => false,
    };
    if cfg!(target_os = "macos") && there && flow.linux_password.is_none() {
        step.said.push(Said { key: "restore".into(), what: What::Warn(says(RESTORE)) });
    }
    // It holds back each mode it hasn't seen until Allow is clicked.
    let guided = matches!(&flow.state, State::DfuAgain { recovery: Some(_), .. });
    if cfg!(target_os = "macos") && (flow.held_back || (cx.program.demo && guided)) {
        step.said.push(Said { key: "allow".into(), what: What::Warn(says(ALLOW)) });
    }
    // Held back for long: macOS asks again when it is plugged in again.
    if cfg!(target_os = "macos") && flow.held_long {
        step.said.push(Said { key: "replug".into(), what: What::Warn(says(REPLUG)) });
    }
    if let Some((_, name)) = &flow.used_by {
        // Once a program and run: the flow forgets the program whenever the
        // device leaves USB for a moment, on every change of its mode.
        step.said.push(Said { key: format!("used by {name}"), what: What::Warn(says(&format!("{name} is using your iPad."))) });
    }
    if let Some(note) = &flow.start_note {
        step.notices.push(Said { key: format!("note {note}"), what: What::Warn(note.clone()) });
    }
    if flow.boot_stalled {
        step.notices.push(Said { key: "stalled".into(), what: What::Warn(says(REPLUG)) });
    }
    // A device in iOS that doesn't say which one it is (locked when it was
    // plugged in): the flow reconnects it by software where usbmuxd gave up
    // on it, and says what is asked of the person, to unlock it or, where
    // that didn't bring it back, to replug it (`Flow::silent`).
    if let Some(silent) = &flow.silent {
        let (asked, waits) = silent.text();
        if let Some(asked) = asked {
            step.notices.push(Said { key: format!("silent {:?}", silent.what), what: What::Warn(asked) });
        }
        step.live = Some(super::flow_view::Live::Now(waits));
    } else if flow.unresponsive && flow.usbmuxd.is_none() {
        step.notices.push(Said { key: "unresponsive".into(), what: What::Warn(orchard_runtime::usbmux::unresponsive_text_for(false).to_owned()) });
    }
    if matches!(flow.split_check, Some(SplitCheck::Locked)) && matches!(flow.state, State::Found { .. }) {
        step.notices.push(Said { key: "locked".into(), what: What::Warn(says("Unlock your iPad and tap **Trust**.")) });
    }
    if flow.storage_changed {
        step.notices.push(Said { key: "storage changed".into(), what: What::Warn("The storage isn't as it was when you approved it. Nothing was erased yet.".into()) });
    }
    // A start that got stuck: under the account's form it is the form's
    // own line; else it is said, and the live line waits with it.
    let form = step.id == StepId::Account;
    match flow.stuck() {
        Some(Stuck::Plug) if !form => {
            step.notices.push(Said { key: "start lost".into(), what: What::Warn(says(orchard_flow::START_LOST)) });
            step.live = Some(super::flow_view::Live::Now(says("Waiting for your iPad")));
        }
        Some(Stuck::Allow) if !form => {
            step.said.push(Said { key: "allow".into(), what: What::Warn(says(ALLOW)) });
            step.live = Some(super::flow_view::Live::Now(ALLOWING.into()));
        }
        _ if flow.held_back && step.ask == Ask::Nothing && !form => step.live = Some(super::flow_view::Live::Now(ALLOWING.into())),
        _ => {}
    }
    // The tool that starts it takes any device: only one may be there.
    // The screen that asks is covered meanwhile, but for the account.
    if flow.refusing() {
        let names: Vec<String> = flow.in_the_way().iter().map(|other| format!("{} · {}", other.name, other.mode)).collect();
        let in_use = flow.in_use();
        let title = in_use.as_ref().map_or(orchard_flow::SEVERAL_TITLE, |said| said.title);
        step.notices.push(Said { key: format!("others {}", names.len()), what: What::Warn(format!("{title}\n{}", names.join("\n"))) });
        if !form && !several {
            let now = if in_use.is_some() { "Waiting for it to be free" } else { "Unplug the ones you don't want to install on" };
            *step = Step { notices: std::mem::take(&mut step.notices), said: std::mem::take(&mut step.said), ..Step::waiting("others", now) };
        }
        return;
    }
    // Nothing reaches a device in iOS without usbmuxd.
    if let Some(problem) = &flow.usbmuxd {
        let (title, body) = problem.text();
        step.notices.push(Said { key: format!("usbmuxd {}", problem.installed), what: What::Warn(says(&body)) });
        if step.ask == Ask::Nothing {
            let asks = problem.command.is_some() && !cx.local.usbmuxd_asked && flow.usbmuxd_fix.is_none();
            let notices = std::mem::take(&mut step.notices);
            let said = std::mem::take(&mut step.said);
            *step = match asks {
                true => {
                    let rows = vec![(if problem.installed { "Start it" } else { "Install it" }.to_owned(), "asks for your password".to_owned()), ("I do it myself".to_owned(), String::new())];
                    Step::new(StepId::Usbmuxd, "usbmuxd").ask(Ask::Select { title: title.to_owned(), rows, on: 0 })
                }
                false => Step::waiting("usbmuxd waits", "Waiting for usbmuxd"),
            };
            (step.notices, step.said) = (notices, said);
        }
        return;
    }
    // A disk file of the name is there already.
    if let Some(path) = flow.disk_exists.as_ref().filter(|_| !cx.local.disk_asked) {
        let notices = std::mem::take(&mut step.notices);
        let mut said = std::mem::take(&mut step.said);
        said.push(Said { key: format!("disk {path}"), what: What::Tell(path.clone()) });
        let rows = vec![("Another file beside it".to_owned(), String::new()), ("Replace it".to_owned(), "erases what is in it".to_owned())];
        *step = match cx.local.disk_replace {
            // Replacing it erases a system: the word, as for any other.
            true => Step::new(StepId::DiskExists, "disk replace").ask(Ask::Erase { things: vec![REPLACED.to_owned()], notes: Vec::new(), above: None }),
            false => Step::new(StepId::DiskExists, "disk exists").ask(Ask::Select { title: "This disk file is there already".into(), rows, on: 0 }),
        };
        (step.notices, step.said) = (notices, said);
    }
}

/// What replacing a disk file erases.
pub const REPLACED: &str = "the system in this disk file";

pub fn act(cx: &Cx, step: &Step, answer: Answer) -> Act {
    let flow = cx.flow;
    match (step.id, answer) {
        (StepId::Device, Answer::Row(i)) => match &flow.state {
            State::Several { devices } => devices.get(i).map_or_else(Act::default, |seen| Act::send([Event::ChooseDevice(seen.device.id.clone())])),
            _ => Act::default(),
        },
        (StepId::Usbmuxd, Answer::Row(i)) => {
            let local = super::flow_view::Local { usbmuxd_asked: true, ..cx.local.clone() };
            Act::send((i == 0).then_some(Event::FixUsbmuxd)).with(local)
        }
        // Left alone, it is the person's to start.
        (StepId::Usbmuxd, Answer::Left) => Act::local(super::flow_view::Local { usbmuxd_asked: true, ..cx.local.clone() }),
        (StepId::DiskExists, Answer::Row(1)) => Act::local(super::flow_view::Local { disk_replace: true, ..cx.local.clone() }),
        // Without the word nothing is replaced: the system goes beside it.
        (StepId::DiskExists, answer @ (Answer::Row(_) | Answer::Word | Answer::Left)) if answer != Answer::Left || cx.local.disk_replace => {
            let mut act = Act::local(super::flow_view::Local { disk_asked: true, disk_replace: false, ..cx.local.clone() });
            act.clash = Some(if answer == Answer::Word { Clash::Replace } else { Clash::Another });
            act
        }
        (_, Answer::Left) => leave(cx),
        _ => Act::default(),
    }
}

/// The person leaves: with the device still in its own system nothing was
/// changed; once it left it, how it gets back.
pub fn leave(cx: &Cx) -> Act {
    let flow = cx.flow;
    let away = match &flow.state {
        State::CreateAccount { .. } | State::ConfirmErase { .. } | State::NotPrepared { .. } => true,
        State::DfuAgain { why, .. } => cx.local.account != super::flow_view::AccountAt::NotYet && why.installs() && cx.at() != Some(UsbMode::Normal),
        _ => false,
    };
    // A launch or a resize left with the device in DFU mode: nothing
    // restarts it from there but its buttons, as after an install's.
    let own = cx.program.app == orchard_flow::App::Launcher || cx.program.ends == super::flow_view::EndsAt::Room;
    let away = away || (own && matches!(cx.at(), Some(UsbMode::Dfu | UsbMode::PwnedDfu)));
    // Out of the ramdisk the device restarts into its own system (an app
    // runs in it already).
    let helped = matches!(flow.state, State::WaitingForIpados { .. } | State::ChooseSplit { .. } | State::SplitDone { .. }) && flow.helper() == Some(orchard_flow::Helper::Ramdisk);
    let line = match (away, helped) {
        (true, _) => cx.back(),
        (_, true) => format!("Nothing was changed. Your {} is restarting into {}", cx.word(), cx.os()),
        _ => "Nothing was changed".to_owned(),
    };
    // The loop tells the flow as it ends, once.
    Act { end: Some(End::Left(line)), ..Act::default() }
}

#[cfg(test)]
mod silent_tests {
    use super::super::flow_view::{self, tests::program, Live, Local, What};
    use orchard_flow::{App, Flow, Silent, SilentDevice};

    /// A device that doesn't say which one it is: what the flow says of
    /// it, in the words the terminal always had.
    #[test]
    fn a_silent_device_is_said_as_the_flow_has_it() {
        let shown = |what: Silent, product: &str| {
            let mut flow = Flow::new();
            flow.options.wait_for_start = true;
            flow.silent = Some(SilentDevice { port: "0x1".into(), product: Some(product.into()), what, tried: false });
            // (Not the general "isn't responding", which is the window's.)
            flow.unresponsive = true;
            let step = flow_view::view(&flow, &program(App::Installer), &Local::default());
            let warned: Vec<String> = step.notices.iter().filter_map(|said| if let What::Warn(text) = &said.what { Some(text.clone()) } else { None }).collect();
            let live = match step.live {
                Some(Live::Now(text)) => text,
                other => panic!("{other:?}"),
            };
            (warned, live)
        };
        assert_eq!(shown(Silent::Unlock, "iPad"), (vec!["Unlock your iPad and tap **Trust**.".to_owned()], "Waiting for your iPad".to_owned()));
        assert_eq!(shown(Silent::Reconnecting, "iPhone"), (vec![], "Reconnecting your iPhone".to_owned()));
        assert_eq!(shown(Silent::Replug, "iPhone"), (vec!["Unlock your iPhone, then unplug the cable at the iPhone and plug it back in.".to_owned()], "Waiting for your iPhone".to_owned()));
    }
}
