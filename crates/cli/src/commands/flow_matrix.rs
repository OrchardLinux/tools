//! Every state the flow can stand in, as the terminal draws it: what the
//! flags approve, and that each state says something and has a way on or
//! out, whatever USB does meanwhile.
use super::*;
use orchard_flow::recovery::{Phase, Run};
use orchard_flow::{step, Again, Effect, Layout, Link, Options, SplitRecord};

fn opts() -> Options {
    Options { wait_for_start: true, from_proxy: true, restart_linux: true, asks_linux_password: true, recommend_named: true, asks_passcode_history: true, settles_storage: true, leaves_recovery: true, ..Default::default() }
}

fn dev() -> Device {
    let mut device = orchard_runtime::demo::the_ipad();
    device.os = OsVersion::Exact(orchard_flow::Version(16, 5, 0));
    device
}

fn layout() -> Layout {
    Layout { total_gb: 128, ipados_gb: 96, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }
}

fn states() -> Vec<(&'static str, State, Option<UsbMode>)> {
    let d = dev;
    let record = SplitRecord { running: true, interrupted: false, approved_apfs_bytes: 96_000_000_000, splittable_bytes: 128_000_000_000, apfs_bytes: 120_000_000_000, step: None, restarts: 0, route: None };
    let acct = Account { username: "tablet".into(), password: "pw".into(), pin: "123456".into(), ssh: true, ..Account::default() };
    use UsbMode::*;
    vec![
        ("Found/Normal", State::Found { device: d(), mode: Normal, confirm_skip: false, restart: false }, Some(Normal)),
        ("Found/Dfu", State::Found { device: d(), mode: Dfu, confirm_skip: false, restart: false }, Some(Dfu)),
        ("Found/Recovery", State::Found { device: d(), mode: Recovery, confirm_skip: false, restart: false }, Some(Recovery)),
        ("Found/Normal/restart", State::Found { device: d(), mode: Normal, confirm_skip: false, restart: true }, Some(Normal)),
        ("Restarting", State::Restarting { device: d(), slow: false }, None),
        ("HelperInstalling", State::HelperInstalling { device: d() }, Some(Normal)),
        ("HelperInstallFailed", State::HelperInstallFailed { device: d(), reason: "no".into() }, Some(Normal)),
        ("HelperSteps", State::HelperSteps { device: d() }, Some(Normal)),
        ("WaitingForIpados", State::WaitingForIpados { device: d(), slow: false }, Some(Dfu)),
        ("ChooseSplit", State::ChooseSplit { device: d(), layout: layout(), omarchy_gb: 32, approved: false }, Some(Normal)),
        ("Splitting", State::Splitting { device: d(), omarchy_gb: 32, link: Link::Up, reopened: false, progress: None }, Some(Normal)),
        ("SplitDone", State::SplitDone { device: d(), omarchy_gb: 32 }, Some(Normal)),
        ("SplitInterrupted", State::SplitInterrupted { device: d(), record: record.clone() }, Some(Normal)),
        ("DfuAgain/Install/Normal/awaits", State::DfuAgain { device: d(), why: Again::Install, seen: Some(Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false }, Some(Normal)),
        ("DfuAgain/Install/started", State::DfuAgain { device: d(), why: Again::Install, seen: Some(Normal), recovery: None, again: false, awaits_start: false, by_hand: false, started: true }, Some(Normal)),
        ("DfuAgain/Install/guided-hold", State::DfuAgain { device: d(), why: Again::Install, seen: Some(Recovery), recovery: Some(Run { device: d(), phase: Phase::Hold }), again: false, awaits_start: false, by_hand: false, started: true }, Some(Recovery)),
        ("DfuAgain/Install/guided-ready", State::DfuAgain { device: d(), why: Again::Install, seen: Some(Recovery), recovery: Some(Run { device: d(), phase: Phase::ready() }), again: false, awaits_start: false, by_hand: false, started: false }, Some(Recovery)),
        ("DfuAgain/Install/by-hand", State::DfuAgain { device: d(), why: Again::Install, seen: Some(Normal), recovery: None, again: false, awaits_start: false, by_hand: true, started: false }, Some(Normal)),
        ("DfuAgain/Prepare/Normal/awaits", State::DfuAgain { device: d(), why: Again::Prepare, seen: Some(Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false }, Some(Normal)),
        ("DfuAgain/Retry/None", State::DfuAgain { device: d(), why: Again::Retry, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false }, None),
        ("CreateAccount/env-none", State::CreateAccount { device: d(), account: acct.clone(), env: None, erase_approved: false, slow: false }, Some(Dfu)),
        ("CreateAccount/env", State::CreateAccount { device: d(), account: acct.clone(), env: Some(layout()), erase_approved: false, slow: false }, Some(Install)),
        ("NotPrepared", State::NotPrepared { device: d(), env: Some(Layout { ipados_gb: 128, ..layout() }) }, Some(Install)),
        ("Installing", State::Installing { device: d(), percent: 3, link: Link::Up, streamed: false, step: None }, Some(Install)),
        ("Installing/streamed", State::Installing { device: d(), percent: 100, link: Link::Up, streamed: true, step: None }, Some(Install)),
        ("InstallFailed", State::InstallFailed { device: d() }, Some(Install)),
        ("Starting", State::Starting { device: d(), title: "Omarchy A".into() }, Some(Install)),
        ("Launching", State::Launching { device: d() }, Some(Dfu)),
        ("ChooseEntry", State::ChooseEntry { device: d(), entries: vec![orchard_flow::Entry { id: "a".into(), title: "A".into(), kernel: "6".into(), default: true }, orchard_flow::Entry { id: "b".into(), title: "B".into(), kernel: "6".into(), default: false }], selected: 0 }, Some(M1n1)),
        ("NothingInstalled", State::NothingInstalled { device: d() }, Some(M1n1)),
    ]
}

fn flow_of(state: State, at: Option<UsbMode>, helper: Option<Helper>) -> Flow {
    let mut flow = Flow::new();
    flow.options = Options { helper, ..opts() };
    flow.at = at.and_then(|mode| state.device().map(|device| (device.id.clone(), mode)));
    flow.release = Some(orchard_flow::ReleaseInfo { name: "Omarchy A".into(), account_user: Some("tablet".into()), account_pin: true, ..Default::default() });
    flow.system_chosen = true;
    flow.companion = true;
    flow.state = state;
    flow
}

fn ask_kind(ask: &Ask) -> String {
    match ask {
        Ask::Nothing => "-".into(),
        Ask::List { title, .. } | Ask::Select { title, .. } | Ask::Pick { title, .. } | Ask::Line { title, .. } | Ask::Steps { title, .. } => format!("ask[{title}]"),
        Ask::Erase { .. } => "ask[erase]".into(),
        Ask::Account { .. } => "ask[account]".into(),
        Ask::Place(..) => "ask[place]".into(),
        Ask::Storage { .. } => "ask[storage]".into(),
        Ask::Failed { why } => format!("failed[{why}]"),
    }
}

fn kind(state: &State) -> String {
    let text = format!("{state:?}");
    let name: String = text.chars().take_while(|c| c.is_alphanumeric()).collect();
    match state {
        State::DfuAgain { why, seen, recovery, again, awaits_start, by_hand, started, .. } => format!("DfuAgain({why:?},seen={seen:?},run={},again={again},awaits={awaits_start},hand={by_hand},started={started})", recovery.as_ref().map(|r| format!("{:?}", r.phase)).unwrap_or_default()),
        State::Found { mode, restart, .. } => format!("Found({mode:?},restart={restart})"),
        State::CreateAccount { env, slow, .. } => format!("CreateAccount(env={},slow={slow})", env.is_some()),
        State::WaitingForIpados { slow, .. } => format!("WaitingForIpados(slow={slow})"),
        State::WaitPwned { left, failed, restarting, .. } => format!("WaitPwned(left={left},failed={failed},restarting={restarting})"),
        State::Installing { link, streamed, .. } => format!("Installing({link:?},streamed={streamed})"),
        State::Splitting { link, .. } => format!("Splitting({link:?})"),
        _ => name,
    }
}

/// The view of `flow`, with what it sends by itself applied, until it settles.
fn settle_view(app: App, program: &Program, mut flow: Flow, effects: &mut Vec<String>) -> (Flow, Step) {
    let mut local = Local { account: AccountAt::Done, ..Local::default() };
    let mut sent: Option<String> = None;
    for _ in 0..6 {
        local = settle(&local, &flow);
        let step = view(&flow, program, &local);
        if let Some(l) = &step.local {
            local = l.clone();
        }
        if step.send.is_empty() || sent.as_ref() == Some(&step.key) {
            return (flow, step);
        }
        sent = Some(step.key.clone());
        for event in step.send.clone() {
            let (next, out) = step_flow(app, flow, event);
            effects.extend(out);
            flow = next;
        }
    }
    let step = view(&flow, program, &local);
    (flow, step)
}

fn step_flow(app: App, flow: Flow, event: Event) -> (Flow, Vec<String>) {
    let (flow, effects) = step(app, flow, event);
    let names = effects.iter().filter(|e| !matches!(e, Effect::Fetch(_))).map(|e| format!("{e:?}").chars().take_while(|c| c.is_alphanumeric()).collect()).collect();
    (flow, names)
}


const GB: u64 = 1_000_000_000;

/// 64 GB, iOS uses 20 of its 54 and its snapshot holds it at 50; with
/// `outside`, a Debian after it.
fn held(outside: bool) -> Layout {
    use orchard_flow::{Exact, HeldSnapshot, Partition};
    let snapshot = HeldSnapshot { name: "com.apple.os.update-1".into(), frees_gb: Some(20), removable: true, runs_from: false, reason: None };
    Layout {
        total_gb: 64,
        ipados_gb: 54,
        ipados_used_gb: 20,
        ipados_floor_gb: 50,
        exact: Some(Exact { total: 64 * GB, ipados: 54 * GB, used: 20 * GB, floor: 50 * GB }),
        snapshot: Some(snapshot),
        outside: if outside { vec![Partition { name: "Debian".into(), filesystem: "ext4".into(), gb: 10 }] } else { Vec::new() },
        goes: None,
        outside_bytes: if outside { 10 * GB } else { 0 },
        stays: vec![],
    }
}

/// The split screen of a device whose storage the ramdisk resizes.
fn splitting(layout: Layout, only_room: bool) -> Flow {
    let mut device = dev();
    device.routes.access.insert(0, orchard_flow::Access { named: false, helper: Helper::Ramdisk, versions: vec![(orchard_flow::Version(12, 0, 0), None)] });
    let mut flow = flow_of(State::ChooseSplit { device, layout, omarchy_gb: 10, approved: false }, Some(UsbMode::Normal), Some(Helper::Ramdisk));
    flow.options.only_room = only_room;
    flow
}

/// The flow after `events`, and what it started.
fn sent(flow: Flow, events: &[Event]) -> (Flow, Vec<Effect>) {
    sent_as(App::Installer, flow, events)
}

fn sent_as(app: App, mut flow: Flow, events: &[Event]) -> (Flow, Vec<Effect>) {
    let mut effects = Vec::new();
    for event in events {
        let (next, out) = step(app, flow, event.clone());
        effects.extend(out.into_iter().filter(|e| !matches!(e, Effect::Fetch(_))));
        flow = next;
    }
    (flow, effects)
}

/// A size from the flags that needs the snapshot gone: only
/// --remove-snapshot approves that. --yes and --erase-linux approve the
/// partitions after iOS and nothing else, so the word is asked.
#[test]
fn a_size_from_the_flags_removes_the_snapshot_only_when_named() {
    let size = Answers { split: Some(Some(30)), ..Default::default() };
    for outside in [false, true] {
        for (what, answers, only_room, approved) in [
            ("resize --size 30 --erase-linux", Answers { erase_linux: true, ..size.clone() }, true, false),
            ("install --split 30 --yes", Answers { yes: true, ..size.clone() }, false, false),
            ("resize --size 30 --remove-snapshot", Answers { remove_snapshot: true, ..size.clone() }, true, !outside),
            ("install --split 30 --remove-snapshot", Answers { remove_snapshot: true, ..size.clone() }, false, !outside),
            ("resize --size 30 --erase-linux --remove-snapshot", Answers { erase_linux: true, remove_snapshot: true, ..size.clone() }, true, true),
            ("install --split 30 --yes --remove-snapshot", Answers { yes: true, remove_snapshot: true, ..size.clone() }, false, true),
        ] {
            let what = format!("{what}, a partition after iOS: {outside}");
            let program = Program { app: App::Installer, answers, ends: if only_room { EndsAt::Room } else { EndsAt::Started }, demo: false, ready: 0 };
            let flow = splitting(held(outside), only_room);
            let local = Local { account: AccountAt::Done, ..Local::default() };
            let shown = view(&flow, &program, &local);
            if !approved {
                // Asked, with everything that goes named, and nothing sent.
                let Ask::Erase { things, .. } = &shown.ask else { panic!("{what}: {shown:?}") };
                assert_eq!(things.len(), 1 + usize::from(outside), "{what}");
                assert!(things[0].starts_with("the system snapshot") && shown.send.is_empty(), "{what}: {shown:?}");
                // The typed word is the approval.
                let act = act(&flow, &program, &local, &shown, Answer::Word);
                assert!(act.send.contains(&Event::MarkSnapshot(true)), "{what}: {:?}", act.send);
                let (_, effects) = sent(flow, &act.send);
                assert!(effects.iter().any(|e| matches!(e, Effect::RemoveSnapshot { .. })), "{what}: {effects:?}");
                continue;
            }
            assert_eq!(shown.ask, Ask::Nothing, "{what}: {shown:?}");
            assert!(shown.send.contains(&Event::MarkSnapshot(true)), "{what}: {:?}", shown.send);
            let (_, effects) = sent(flow, &shown.send);
            assert!(effects.iter().any(|e| matches!(e, Effect::RemoveSnapshot { .. })), "{what}: {effects:?}");
        }
    }
}

/// The storage screen under the flags: what a marked size erases is
/// approved only as far as the flags name it.
#[test]
fn the_storage_screen_takes_from_the_flags_only_what_they_name() {
    for (answers, snapshot, partition) in [
        (Answers::default(), false, false),
        (Answers { yes: true, ..Default::default() }, false, true),
        (Answers { erase_linux: true, ..Default::default() }, false, true),
        (Answers { remove_snapshot: true, ..Default::default() }, true, false),
        (Answers { yes: true, remove_snapshot: true, ..Default::default() }, true, true),
    ] {
        let program = Program { app: App::Installer, answers, ends: EndsAt::Started, demo: false, ready: 0 };
        let shown = view(&splitting(held(true), false), &program, &Local { account: AccountAt::Done, ..Local::default() });
        let Ask::Storage { approved, .. } = &shown.ask else { panic!("{shown:?}") };
        assert_eq!(approved.iter().any(|thing| thing.starts_with("the system snapshot")), snapshot, "{approved:?}");
        assert_eq!(approved.iter().any(|thing| thing.starts_with("Debian")), partition, "{approved:?}");
    }
}

/// A size marked on the storage screen that needs the snapshot gone, with
/// a Linux partition after iOS: the flow asks once more for the partition
/// before it removes anything, and the answer covers both.
#[test]
fn a_marked_size_with_the_snapshot_and_a_linux_after_it_starts() {
    let program = Program { app: App::Installer, answers: Answers::default(), ends: EndsAt::Started, demo: false, ready: 0 };
    let flow = splitting(held(true), false);
    let local = Local { account: AccountAt::Done, ..Local::default() };
    let asked = view(&flow, &program, &local);
    assert_eq!(asked.id, StepId::Split, "{asked:?}");
    let marked = Marked { size: super::super::split_bar::Chosen { bytes: 34 * GB, ..Default::default() }, removing: true };
    let act = act(&flow, &program, &local, &asked, Answer::Marked(marked));
    let (flow, effects) = sent(flow, &act.send);
    assert!(matches!(effects[..], [Effect::RemoveSnapshot { .. }]), "{effects:?}");
    // What turns now has something running behind it.
    assert!(flow.snapshot_busy());
    let after = view(&flow, &program, &settle(&act.local.unwrap(), &flow));
    assert_eq!((after.key.as_str(), &after.ask), ("snapshot", &Ask::Nothing));
    assert!(after.live.is_some());
}

/// A disk file of the name is there: replacing it erases a system, so it
/// takes the typed word; without it the system goes beside it.
#[test]
fn replacing_a_disk_file_takes_the_word() {
    use orchard_runtime::disk_file::Clash;
    let program = Program { app: App::Installer, answers: Answers { disk: true, ..Default::default() }, ends: EndsAt::Started, demo: false, ready: 0 };
    let mut flow = flow_of(State::Connect, None, None);
    flow.disk_exists = Some("/tmp/omarchy-a.img".into());
    let local = Local::default();
    let asked = view(&flow, &program, &local);
    assert!(matches!(&asked.ask, Ask::Select { title, .. } if title == "This disk file is there already"), "{asked:?}");
    // "Another file beside it" needs nothing more.
    assert_eq!(act(&flow, &program, &local, &asked, Answer::Row(0)).clash, Some(Clash::Another));
    // "Replace it": nothing is answered yet.
    let replace = act(&flow, &program, &local, &asked, Answer::Row(1));
    assert_eq!(replace.clash, None);
    let local = replace.local.unwrap();
    let word = view(&flow, &program, &local);
    assert_eq!(word.ask, Ask::Erase { things: vec!["the system in this disk file".into()], notes: Vec::new(), above: None });
    let typed = act(&flow, &program, &local, &word, Answer::Word);
    assert_eq!((typed.clash, typed.end.is_none()), (Some(Clash::Replace), true));
    let left = act(&flow, &program, &local, &word, Answer::Left);
    assert_eq!((left.clash, left.end.is_none()), (Some(Clash::Another), true));
}

/// A start that fails with the device left in pwned DFU mode (the way in
/// worked, a later stage didn't): "Try again" starts it again from there.
#[test]
fn a_failed_start_left_in_pwned_dfu_is_tried_again() {
    for app in [App::Installer, App::Launcher] {
        let program = Program { app, answers: Answers::default(), ends: EndsAt::Started, demo: false, ready: 0 };
        let acct = Account { username: "tablet".into(), password: "pw".into(), pin: "123456".into(), ssh: true, ..Account::default() };
        let state = match app {
            App::Installer => State::CreateAccount { device: dev(), account: acct, env: None, erase_approved: false, slow: false },
            App::Launcher => State::Launching { device: dev() },
        };
        let mut flow = flow_of(state, Some(UsbMode::Dfu), None);
        flow = step(app, flow, Event::Attached { device: dev(), mode: UsbMode::PwnedDfu }).0;
        flow = step(app, flow, Event::ChainFailed("the second stage didn't start".into())).0;
        assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, seen: Some(UsbMode::PwnedDfu), .. }), "{:?}", flow.state);
        let local = Local { account: AccountAt::Done, ..Local::default() };
        let asked = view(&flow, &program, &local);
        assert_eq!(asked.id, StepId::StartFailed, "{asked:?}");
        let local = act(&flow, &program, &local, &asked, Answer::Row(0)).local.unwrap();
        let tried = view(&flow, &program, &local);
        assert_eq!((tried.key.as_str(), tried.send.clone()), ("dfu there", vec![Event::Continue]));
        let mut effects = Vec::new();
        for event in tried.send {
            let (next, out) = step(app, flow, event);
            effects.extend(out.into_iter().filter(|e| !matches!(e, Effect::Fetch(_))));
            flow = next;
        }
        // Something was started, and the step moved on.
        assert!(!effects.is_empty(), "{app:?}");
        assert!(!matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }), "{app:?}: {:?}", flow.state);
    }
}

/// The same where the flow takes no start from pwned DFU mode (the start
/// of the way in that makes room): nothing is sent that nothing would
/// take. The buttons lead out of this mode, so their steps are drawn, and
/// DFU mode reached with them goes on.
#[test]
fn where_nothing_would_start_the_buttons_steps_are_drawn() {
    let app = App::Installer;
    let program = Program { app, answers: Answers::default(), ends: EndsAt::Started, demo: false, ready: 0 };
    for helper in [None, Some(Helper::Palera1n), Some(Helper::Ramdisk)] {
        let mut flow = flow_of(State::WaitingForIpados { device: dev(), slow: false }, Some(UsbMode::Dfu), helper);
        for event in [Event::Attached { device: dev(), mode: UsbMode::PwnedDfu }, Event::ChainFailed("the second stage didn't start".into())] {
            flow = step(app, flow, event).0;
        }
        assert!(matches!(flow.state, State::DfuAgain { why: Again::RetryPrepare, seen: Some(UsbMode::PwnedDfu), .. }) && !flow.tries_again(app), "{}", kind(&flow.state));
        let local = Local { account: AccountAt::Done, ..Local::default() };
        // The round is the buttons' run there (the flow's `by_hand`): their
        // counted steps are the step, with no "Try again" in between that
        // would start nothing.
        assert!(matches!(flow.state, State::DfuAgain { by_hand: true, .. }) && flow.hand_waits(), "{}", kind(&flow.state));
        let tried = view(&flow, &program, &local);
        assert_eq!(tried.id, StepId::DfuList, "{tried:?}");
        // First that the start failed, and why.
        assert!(tried.notices.iter().any(|said| said.what == What::Warn("Starting iPadOS didn't work: the second stage didn't start".into())), "{:?}", tried.notices);
        let Ask::Steps { rows, .. } = &tried.ask else { panic!("{tried:?}") };
        assert!(rows.len() > 1 && tried.waits, "{tried:?}");
        // Esc leaves it.
        assert!(act(&flow, &program, &local, &tried, Answer::Left).end.is_some());
        // The buttons: off USB, and back in DFU mode.
        let (flow, _) = sent(flow, &tried.send);
        let (flow, _) = sent(flow, &[Event::Detached { id: dev().id }, Event::Attached { device: dev(), mode: UsbMode::Dfu }]);
        assert!(!matches!(flow.state, State::DfuAgain { why: Again::RetryPrepare, seen: Some(UsbMode::PwnedDfu), .. }), "{}", kind(&flow.state));
    }
}

/// Held back by macOS for long: the plug put in again brings its question
/// back, and that is said. A run that ends in DFU mode waits there for
/// Allow, since no program can open the device before, and ends once the
/// flow says the wait is over.
#[test]
fn a_device_held_back_is_asked_to_be_replugged_and_waited_for() {
    let app = App::Launcher;
    let program = Program { app, answers: Answers::default(), ends: EndsAt::Dfu, demo: false, ready: 0 };
    let mut flow = flow_of(State::Found { device: dev(), mode: UsbMode::Dfu, confirm_skip: false, restart: false }, Some(UsbMode::Dfu), None);
    flow.options.stop_in_dfu = true;
    let local = Local::default();
    assert!(matches!(view(&flow, &program, &local).end, Some(End::Reached(_))));
    let (flow, _) = sent_as(app, flow, &[Event::HeldBack(true)]);
    assert!(flow.waits_for_allow());
    let held = view(&flow, &program, &local);
    assert_eq!((held.end.is_none(), held.live.clone()), (true, Some(Live::Now(step_device::ALLOWING.into()))));
    let said = |step: &Step| step.notices.iter().chain(&step.said).any(|said| matches!(&said.what, What::Warn(text) if text.contains("plug it back in")));
    assert!(!said(&held));
    let (flow, _) = sent_as(app, flow, &[Event::HeldLong]);
    let long = view(&flow, &program, &local);
    assert_eq!((long.end.is_none(), said(&long)), (true, cfg!(target_os = "macos")));
    // Esc leaves the wait.
    assert!(act(&flow, &program, &local, &long, Answer::Left).end.is_some());
    // The wait is over, or Allow was clicked: the run ends as reached.
    let (over, _) = sent_as(app, flow.clone(), &[Event::HeldLong]);
    assert!(!over.waits_for_allow() && matches!(view(&over, &program, &local).end, Some(End::Reached(_))));
    let (allowed, _) = sent_as(app, flow, &[Event::HeldBack(false)]);
    assert!(matches!(view(&allowed, &program, &local).end, Some(End::Reached(_))));
}

/// The split screen names a partition after iOS as its system, with its
/// boot partition counted into it: nothing after iOS is left out, and the
/// GB add up. A label no system has stays as it is, a helper too where no
/// system follows it.
#[test]
fn the_split_screen_names_systems_and_keeps_the_total() {
    use orchard_flow::Partition;
    let part = |name: &str, filesystem: &str, gb: u32| Partition { name: name.into(), filesystem: filesystem.into(), gb };
    let outside = vec![part("BOOT", "FAT32", 1), part("omarchy-a", "ext4", 20), part("Data", "ext4", 9), part("BOOT", "FAT32", 1)];
    let lay = Layout { outside: outside.clone(), outside_bytes: 31 * GB, ..held(false) };
    let mut flow = splitting(lay, true);
    flow.systems = vec![orchard_flow::System { id: "omarchy-a".into(), name: "Omarchy A".into(), channels: Vec::new(), formerly: Vec::new(), unavailable: Default::default() }];
    let program = Program { app: App::Installer, answers: Answers::default(), ends: EndsAt::Room, demo: false, ready: 0 };
    let shown = view(&flow, &program, &Local { account: AccountAt::Done, ..Local::default() });
    let Ask::Storage { disk, .. } = &shown.ask else { panic!("{shown:?}") };
    assert_eq!(disk.parts, [("Omarchy A".to_owned(), 21), ("Data".to_owned(), 9), ("BOOT".to_owned(), 1)]);
    assert_eq!(disk.parts.iter().map(|(_, gb)| gb).sum::<u32>(), outside.iter().map(|p| p.gb).sum::<u32>());
    assert_eq!(disk.erased(false), ["Omarchy A (21 GB)", "Data (9 GB)", "BOOT (1 GB)"]);
}

/// The one picked among several is off USB: the run says which device it
/// waits for, with a key to choose another, and Esc leaves.
#[test]
fn the_chosen_device_is_waited_for_by_name() {
    let app = App::Installer;
    let program = Program { app, answers: Answers::default(), ends: EndsAt::Started, demo: false, ready: 0 };
    let other = Device { id: orchard_flow::DeviceId("beef".into()), name: "iPhone X".into(), ..dev() };
    let several = State::Several { devices: vec![orchard_flow::Seen { device: dev(), mode: UsbMode::Normal }, orchard_flow::Seen { device: other, mode: UsbMode::Normal }] };
    let mut flow = flow_of(State::Connect, None, None);
    flow.state = several;
    let (flow, _) = sent(flow, &[Event::ChooseDevice(dev().id), Event::Detached { id: dev().id }]);
    let Some(awaited) = flow.awaits_chosen().cloned() else { panic!("{}", kind(&flow.state)) };
    let local = Local::default();
    let shown = view(&flow, &program, &local);
    assert_eq!(shown.live, Some(Live::Now(format!("Waiting for your {} (c: choose another)", awaited.name))));
    assert_eq!(act(&flow, &program, &local, &shown, Answer::Char('c')).send, vec![Event::ChooseAgain]);
    assert!(matches!(act(&flow, &program, &local, &shown, Answer::Left).end, Some(End::Left(_))));
    let (again, _) = sent(flow, &[Event::ChooseAgain]);
    assert!(again.awaits_chosen().is_none());
}

/// Every state of the flow after each thing USB can do to it, as a run
/// that `ends` so draws it: `each` gets what led there, the flow and its
/// step.
fn walked(ends: EndsAt, demo: bool, each: &mut dyn FnMut(String, &Program, &Flow, &Step)) {
    walked_with(&|_| {}, ends, demo, each)
}

/// [`walked`], for a release changed by `kind`.
fn walked_with(release: &dyn Fn(&mut orchard_flow::ReleaseInfo), ends: EndsAt, demo: bool, each: &mut dyn FnMut(String, &Program, &Flow, &Step)) {
    use UsbMode::*;
    for app in [App::Installer, App::Launcher] {
        for helper in [None, Some(Helper::Ramdisk)] {
            if app == App::Launcher && helper.is_some() {
                continue;
            }
            let program = Program { app, answers: Answers::default(), ends, demo, ready: 0 };
            for (name, state, at) in states() {
                let launcher_state = matches!(state, State::Launching { .. } | State::ChooseEntry { .. } | State::NothingInstalled { .. });
                let installer_state = matches!(
                    state,
                    State::HelperInstalling { .. }
                        | State::HelperInstallFailed { .. }
                        | State::HelperSteps { .. }
                        | State::WaitingForIpados { .. }
                        | State::ChooseSplit { .. }
                        | State::Splitting { .. }
                        | State::SplitDone { .. }
                        | State::SplitInterrupted { .. }
                        | State::CreateAccount { .. }
                        | State::NotPrepared { .. }
                        | State::Installing { .. }
                        | State::InstallFailed { .. }
                );
                if (app == App::Installer && launcher_state) || (app == App::Launcher && installer_state) {
                    continue;
                }
                let id = dev().id;
                let mut events: Vec<(String, Vec<Event>)> = vec![
                    ("(as is)".into(), vec![]),
                    ("Detached".into(), vec![Event::Detached { id: id.clone() }]),
                    ("Detached+Timeout+AwayLong".into(), vec![Event::Detached { id: id.clone() }, Event::Timeout, Event::AwayLong]),
                    ("Timeout".into(), vec![Event::Timeout]),
                    ("ChainFailed".into(), vec![Event::ChainFailed("no".into())]),
                    ("HeldBack".into(), vec![Event::HeldBack(true)]),
                    ("HeldBack+HeldLong".into(), vec![Event::HeldBack(true), Event::HeldLong]),
                    ("CompanionLost".into(), vec![Event::CompanionLost]),
                    ("RecoveryFailed".into(), vec![Event::RecoveryFailed("locked".into())]),
                    ("LockRefused".into(), vec![Event::LockRefused(Some("held by orchard load\nWait".into()))]),
                    ("Usbmuxd".into(), vec![Event::Usbmuxd(Some(orchard_flow::Usbmuxd { installed: true, command: None }))]),
                    ("Others".into(), vec![Event::Others(vec![orchard_flow::Other { name: "iPhone X".into(), mode: "ios".into(), held_by: None }])]),
                ];
                for mode in [Normal, Recovery, Dfu, PwnedDfu, Install, Installed, Pongo, M1n1] {
                    events.push((format!("Attached({mode:?})"), vec![Event::Attached { device: dev(), mode }]));
                    events.push((format!("Detached,Attached({mode:?})"), vec![Event::Detached { id: id.clone() }, Event::Attached { device: dev(), mode }]));
                }
                let other = Device { id: orchard_flow::DeviceId("beef".into()), ..dev() };
                events.push(("Attached(other,Normal)".into(), vec![Event::Attached { device: other, mode: Normal }]));
                for (label, sent) in events {
                    let mut flow = flow_of(state.clone(), at, helper);
                    release(flow.release.as_mut().expect("a release"));
                    flow.options.quiet_fetches = true;
                    flow.options.leaves_proxy = app == App::Launcher;
                    flow.options.only_room = ends == EndsAt::Room;
                    let mut effects = Vec::new();
                    for event in sent {
                        let (next, out) = step_flow(app, flow, event);
                        effects.extend(out);
                        flow = next;
                    }
                    let (flow, shown) = settle_view(app, &program, flow, &mut effects);
                    each(format!("{app:?} {helper:?} {name} + {label} => {}", kind(&flow.state)), &program, &flow, &shown);
                }
            }
        }
    }
}

/// Every state the flow can stand in, after everything USB can do to it:
/// the terminal's step says something, and there is a way on or out. A
/// question is one, an end is one, and so is Esc at a step that waits.
/// The only steps that wait without a key are those behind which
/// something runs that ends them, named here.
#[test]
fn every_state_after_every_usb_event_says_something_and_can_be_left() {
    says_and_can_be_left(&|_| {});
}

/// The same for a release of each kind a system may declare: no account,
/// USB debugging as the way in, its own kernel, and all three (Android).
#[test]
fn every_state_says_something_and_can_be_left_for_a_release_of_each_kind() {
    use orchard_flow::WayIn;
    let kinds: [fn(&mut orchard_flow::ReleaseInfo); 4] = [
        |r| r.no_account = true,
        |r| r.access = WayIn::Adb,
        |r| r.own_kernel = true,
        |r| (r.no_account, r.access, r.own_kernel) = (true, WayIn::Adb, true),
    ];
    for kind in kinds {
        says_and_can_be_left(&kind);
    }
}

fn says_and_can_be_left(kind: &dyn Fn(&mut orchard_flow::ReleaseInfo)) {
    let mut wrong = Vec::new();
    let mut rows = 0;
    walked_with(kind, EndsAt::Started, false, &mut |what, program, flow, shown| {
        rows += 1;
        let local = Local { account: AccountAt::Done, ..Local::default() };
        let says = shown.end.is_some() || shown.ask != Ask::Nothing || matches!(&shown.live, Some(Live::Now(text) | Live::At(text, _) | Live::Percent(text, _) | Live::Fetching(text, _)) if !text.is_empty());
        // Behind these something runs that ends the step: the
        // install and the resize, which a guard holds (Ctrl-C
        // twice), and the cancel of a resize.
        let runs = shown.guard.is_some() && matches!(flow.state, State::Installing { .. } | State::Splitting { .. });
        let out = shown.end.is_some() || shown.ask != Ask::Nothing || runs || (shown.guard.is_none() && act(flow, program, &settle(&local, flow), &shown, Answer::Left).end.is_some());
        if !says || !out {
            wrong.push(format!("{what} key={} {} says={says} out={out}", shown.key, ask_kind(&shown.ask)));
        }
    });
    assert!(rows > 1500, "{rows}");
    assert!(wrong.is_empty(), "{} of {rows}:\n{}", wrong.len(), wrong.join("\n"));
}

/// A demo stays in the flow, whatever is chosen: outside it nothing is
/// pretended, and the run would go on with a real device, real USB and
/// real downloads. Every state, every USB event and every answer to every
/// question: no step and no answer ends a demo for a way outside the flow.
#[test]
fn no_choice_in_a_demo_leaves_the_flow() {
    for ends in [EndsAt::Started, EndsAt::Room, EndsAt::Dfu] {
        let mut rows = 0;
        walked(ends, true, &mut |what, program, flow, shown| {
            rows += 1;
            assert!(!matches!(shown.end, Some(End::Route(_))), "{what}: {shown:?}");
            let choices = match &shown.ask {
                Ask::List { rows, .. } => rows.len(),
                Ask::Select { rows, .. } => rows.len(),
                Ask::Pick { names, .. } => names.len(),
                _ => 0,
            };
            let mut answers: Vec<Answer> = (0..choices).map(Answer::Row).collect();
            answers.extend([Answer::Word, Answer::Left]);
            for answer in answers {
                // A way chosen ends the run where the next step says so.
                let local = settle(&Local { account: AccountAt::Done, ..Local::default() }, flow);
                let act = act(flow, program, &local, shown, answer.clone());
                assert!(!matches!(act.end, Some(End::Route(_))), "{what}, {answer:?}");
                let after = view(flow, program, &act.local.unwrap_or(local));
                assert!(!matches!(after.end, Some(End::Route(_))), "{what}, {answer:?}: {after:?}");
            }
        });
        assert!(rows > 1500, "{rows}");
    }
    // The walk does reach such a choice: outside a demo a resize ends
    // there for the way with an app.
    let mut reached = false;
    walked(EndsAt::Room, false, &mut |_, program, flow, shown| {
        let local = settle(&Local { account: AccountAt::Done, ..Local::default() }, flow);
        let rows = if let Ask::Select { rows, .. } = &shown.ask { rows.len() } else { 0 };
        for row in 0..rows {
            let chosen = act(flow, program, &local, shown, Answer::Row(row)).local.unwrap_or_else(|| local.clone());
            reached |= matches!(view(flow, program, &chosen).end, Some(End::Route(_)));
        }
    });
    assert!(reached);
}
