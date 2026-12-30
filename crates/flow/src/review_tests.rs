//! What the whole review of the terminal's flow found, turned round: each
//! test holds what was missing then.
use crate::*;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// An iPad (6th generation) on iPadOS 16.5: the ramdisk route by name,
/// palera1n and Dopamine; started by iBSS, palera1n or checkra1n.
fn ipad6() -> Device {
    Device {
        id: DeviceId("0x1A2B".into()),
        board: "j71b".into(),
        name: "iPad (6th generation)".into(),
        model: Model::IpadHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Exact(v("16.5")),
        routes: Routes {
            access: vec![
                Access { named: true, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] },
                Access { named: false, helper: Helper::Palera1n, versions: vec![(v("15.0"), None)] },
                Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1")))] },
            ],
            boot: vec![Start::Ibss, Start::Palera1n, Start::Checkra1n],
            kdfu: false,
        },
        arm: false,
        a11: false,
        passcode: None,
        whole_device: false,
    }
}

/// What `orchard install` runs with.
fn terminal() -> Options {
    Options {
        recommend_named: true,
        wait_for_start: true,
        from_proxy: true,
        restart_linux: true,
        asks_linux_password: true,
        asks_passcode_history: true,
        settles_storage: true,
        leaves_recovery: true,
        reconnects: true,
        leaves_proxy: true,
        quiet_fetches: true,
        ..Options::default()
    }
}

fn seen(device: Device, mode: UsbMode) -> Event {
    Event::Attached { device, mode }
}

fn run(app: App, flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let (mut flow, mut effects) = (flow, Vec::new());
    for event in events {
        let (next, mut e) = step(app, flow, event);
        flow = next;
        effects.append(&mut e);
    }
    (flow, effects)
}

fn fetches(effects: &[Effect]) -> Vec<Asset> {
    effects.iter().filter_map(|e| if let Effect::Fetch(a) = e { Some(*a) } else { None }).collect()
}

/// Everything but the fetches.
fn acts(effects: &[Effect]) -> Vec<Effect> {
    effects.iter().filter(|e| !matches!(e, Effect::Fetch(_))).cloned().collect()
}

/// The flow on `state`, the device at `at`, as the terminal runs it.
fn at(state: State, mode: Option<UsbMode>) -> Flow {
    let mut flow = Flow { options: terminal(), ..Flow::new() };
    flow.at = mode.and_then(|mode| state.device().map(|device| (device.id.clone(), mode)));
    flow.release = Some(ReleaseInfo { name: "Omarchy A".into(), account_user: Some("tablet".into()), account_pin: true, ..Default::default() });
    flow.system_chosen = true;
    flow.state = state;
    flow
}

fn account() -> Account {
    Account { username: "tablet".into(), password: "pw".into(), pin: "123456".into(), ssh: true, ..Account::default() }
}

/// 1. A start fails with the device left in pwned DFU mode (gaster got in,
/// a later stage didn't): "Try again" starts from there, in both programs.
#[test]
fn a_start_that_failed_in_pwned_dfu_mode_is_tried_again_there() {
    for app in [App::Installer, App::Launcher] {
        let state = match app {
            App::Installer => State::CreateAccount { device: ipad6(), account: account(), env: None, erase_approved: false, slow: false },
            App::Launcher => State::Launching { device: ipad6() },
        };
        let (flow, _) = run(app, at(state, Some(UsbMode::Dfu)), vec![seen(ipad6(), UsbMode::PwnedDfu), Event::ChainFailed("the second stage didn't start".into())]);
        assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, seen: Some(UsbMode::PwnedDfu), .. }), "{app:?}: {:?}", flow.state);
        assert!(flow.tries_again(app), "{app:?}");
        let (flow, effects) = step(app, flow, Event::Continue);
        match app {
            App::Installer => {
                assert!(matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
                assert!(matches!(acts(&effects)[..], [Effect::BootInstallEnv(_)]), "{effects:?}");
            }
            App::Launcher => {
                assert!(matches!(flow.state, State::Launching { .. }), "{:?}", flow.state);
                assert!(matches!(acts(&effects)[..], [Effect::ListEntries(_)]), "{effects:?}");
            }
        }
        assert!(flow.timer().is_some() || app == App::Launcher, "the start has its timer");
    }
}

/// 1. Where the round is for the helper, pwned DFU mode starts nothing
/// (the helper never starts from it): the flow says so, and the program
/// draws the buttons' steps.
#[test]
fn the_helpers_round_is_not_tried_again_from_pwned_dfu_mode() {
    let app = App::Installer;
    let round = |why, seen| State::DfuAgain { device: ipad6(), why, seen, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let flow = at(round(Again::RetryPrepare, Some(UsbMode::PwnedDfu)), Some(UsbMode::PwnedDfu));
    assert!(!flow.tries_again(app));
    let (after, effects) = step(app, flow.clone(), Event::Continue);
    assert!(acts(&effects).is_empty() && after.state == flow.state, "{effects:?}");
    // Plain DFU mode starts it again, as it did.
    let flow = at(round(Again::RetryPrepare, Some(UsbMode::Dfu)), Some(UsbMode::Dfu));
    assert!(flow.tries_again(app));
    // Off USB, in iOS, in recovery mode: the round first.
    for seen in [None, Some(UsbMode::Normal), Some(UsbMode::Recovery)] {
        assert!(!at(round(Again::Retry, seen), seen).tries_again(app), "{seen:?}");
    }
}

fn entries() -> Vec<Entry> {
    vec![Entry { id: "a".into(), title: "A".into(), kernel: "6".into(), default: true }, Entry { id: "b".into(), title: "B".into(), kernel: "6".into(), default: false }]
}

/// 5. Leaving the list of entries (or "nothing installed") restarts the
/// device out of m1n1's proxy first, for a program that says so; the
/// window's Quit is as it was.
#[test]
fn quit_with_the_entries_listed_takes_the_device_out_of_the_proxy() {
    let app = App::Launcher;
    for state in [State::ChooseEntry { device: ipad6(), entries: entries(), selected: 0 }, State::NothingInstalled { device: ipad6() }] {
        let flow = at(state.clone(), Some(UsbMode::M1n1));
        let (_, effects) = step(app, flow, Event::Quit);
        assert_eq!(acts(&effects), [Effect::LeaveProxy(ipad6().id), Effect::Quit]);
        // The window.
        let mut flow = at(state, Some(UsbMode::M1n1));
        flow.options = Options::default();
        let (_, effects) = step(app, flow, Event::Quit);
        assert_eq!(acts(&effects), [Effect::Quit]);
    }
    // Once an entry starts, nothing is taken back.
    let flow = at(State::Starting { device: ipad6(), title: "A".into() }, Some(UsbMode::M1n1));
    assert_eq!(acts(&step(app, flow, Event::Quit).1), [Effect::Quit]);
}

/// 5. A launch that finds the device in m1n1's proxy (an earlier start
/// ended there) lists its entries from there; the window asks for a
/// restart, as it did, and so does `orchard dfu enter`.
#[test]
fn a_launch_lists_the_entries_of_a_device_found_in_the_proxy() {
    let app = App::Launcher;
    let options = Options { wait_for_start: true, leaves_proxy: true, ..Options::default() };
    let (flow, effects) = run(app, Flow { options: options.clone(), ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::M1n1)]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::M1n1, .. }), "{:?}", flow.state);
    assert!(acts(&effects).is_empty());
    // Nothing to choose there: the program sends it without asking.
    assert_eq!(flow.unasked(app), Some(Event::Continue));
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(matches!(flow.state, State::Launching { .. }), "{:?}", flow.state);
    assert_eq!(acts(&effects), [Effect::ListEntries(ipad6().id)]);
    let (flow, _) = step(app, flow, Event::EntriesListed(entries()));
    assert!(matches!(flow.state, State::ChooseEntry { selected: 0, .. }), "{:?}", flow.state);
    // The window, and a run that ends in DFU mode: a restart first.
    for options in [Options::default(), Options { from_proxy: true, ..Options::default() }, Options { stop_in_dfu: true, ..options }] {
        let (flow, _) = run(app, Flow { options: options.clone(), ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::M1n1)]);
        let State::Found { device, mode, .. } = &flow.state else { panic!("{:?}", flow.state) };
        let view = rules::found(app, &flow.options, device, *mode, false);
        assert!(!view.can_continue && view.next == rules::Next::RestartNormally, "{options:?}");
        let (after, effects) = step(app, flow.clone(), Event::Continue);
        assert!(acts(&effects).is_empty() && after.state == flow.state);
    }
}

/// The round that found Orchard Linux running, waiting for Start.
fn linux_round() -> Flow {
    let state = State::DfuAgain { device: ipad6(), why: Again::Install, seen: Some(UsbMode::Installed), recovery: None, again: false, awaits_start: true, by_hand: false, started: false };
    at(state, Some(UsbMode::Installed))
}

/// 6. A running Linux that takes the restart into recovery mode and stays
/// up: the wait has a timer, and ends in the buttons' run with that said.
#[test]
fn a_linux_that_stays_up_after_its_restart_ends_in_the_buttons_run() {
    for app in [App::Installer, App::Launcher] {
        let flow = linux_round();
        assert!(flow.timer().is_none(), "nothing runs before Start");
        let (flow, effects) = step(app, flow, Event::Continue);
        assert!(effects.iter().any(|e| matches!(e, Effect::RestartLinuxIntoRecovery(_))), "{effects:?}");
        assert_eq!(flow.timer(), Some(("linux-restart", LINUX_RESTART)));
        assert!(!flow.linux_stayed && !flow.hand_waits());
        let (flow, effects) = step(app, flow, Event::Timeout);
        assert!(effects.is_empty());
        assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), by_hand: true, awaits_start: false, started: false, recovery: None, .. }), "{:?}", flow.state);
        assert!(flow.linux_stayed && flow.timer().is_none());
        // The buttons' steps, with Start for their countdown.
        assert!(flow.hand_waits());
        let (flow, _) = step(app, flow, Event::Continue);
        assert!(flow.hand.is_some_and(|hand| hand.running()) && flow.linux_stayed);
        // Said until the device leaves Linux, or the round is over.
        let (gone, _) = step(app, flow.clone(), Event::Detached { id: ipad6().id });
        assert!(gone.linux_stayed, "off USB on its way");
        let (there, _) = step(app, gone, seen(ipad6(), UsbMode::Recovery));
        assert!(!there.linux_stayed);
    }
}

/// 6. The timer runs only while the restart is out: not while Linux asks
/// for its password, again once that is sent, never after a refusal, and
/// not once the device has left USB (that is the restart).
#[test]
fn the_wait_for_a_linux_restart_is_only_for_a_restart_that_is_out() {
    let app = App::Launcher;
    let (flow, _) = step(app, linux_round(), Event::Continue);
    let (asked, _) = step(app, flow.clone(), Event::LinuxNeedsPassword { user: Some("tablet".into()) });
    assert!(asked.timer().is_none());
    // A Timeout that was on its way changes nothing there.
    let (same, _) = step(app, asked.clone(), Event::Timeout);
    assert!(same.state == asked.state && !same.linux_stayed);
    let (sent, effects) = run(app, asked, vec![Event::EditLinuxPassword(Secret::new("pw")), Event::Continue]);
    assert!(matches!(acts(&effects)[..], [Effect::RestartLinuxWithPassword { .. }]), "{effects:?}");
    assert_eq!(sent.timer(), Some(("linux-restart", LINUX_RESTART)));
    let (refused, _) = step(app, flow.clone(), Event::LinuxRefused(LinuxRefusal::NotAllowed, "no".into()));
    assert!(refused.timer().is_none() && !refused.linux_stayed);
    let (gone, _) = step(app, flow, Event::Detached { id: ipad6().id });
    assert!(gone.timer().is_none());
    let (still, _) = step(app, gone.clone(), Event::Timeout);
    assert!(still.state == gone.state && !still.linux_stayed);
}

/// 9. Held back by macOS: after [`HELD_REPLUG`] the flow says that the
/// plug put in again brings the question back, in whatever state; it is
/// over when nothing is held back any more.
#[test]
fn a_device_held_back_for_long_is_asked_to_be_plugged_in_again() {
    let app = App::Installer;
    let round = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: true };
    let flow = at(round, None);
    assert!(flow.held_timer().is_none());
    // The clock's word alone, with nothing held back, says nothing.
    let (flow, _) = step(app, flow, Event::HeldLong);
    assert!(!flow.held_long && !flow.held_over);
    let (flow, _) = step(app, flow, Event::HeldBack(true));
    assert_eq!(flow.held_timer(), Some(("held-replug", HELD_REPLUG)));
    assert!(!flow.held_long);
    let (flow, effects) = step(app, flow, Event::HeldLong);
    assert!(flow.held_long && !flow.held_over && effects.is_empty());
    // Other events leave it said.
    let (flow, _) = run(app, flow, vec![Event::Timeout, Event::AwayLong, Event::HeldBack(true)]);
    assert!(flow.held_long);
    assert_eq!(flow.held_timer(), Some(("held-allow", std::time::Duration::from_secs(105))));
    let (over, _) = step(app, flow.clone(), Event::HeldLong);
    assert!(over.held_long && over.held_over && over.held_timer().is_none());
    // Allow was clicked (or it was unplugged): all over, and anew next time.
    for flow in [flow, over] {
        let (flow, _) = step(app, flow, Event::HeldBack(false));
        assert!(!flow.held_long && !flow.held_over && flow.held_timer().is_none());
        let (flow, _) = step(app, flow, Event::HeldBack(true));
        assert_eq!(flow.held_timer(), Some(("held-replug", HELD_REPLUG)));
    }
}

/// 9. `orchard dfu enter`: in DFU mode and held back, the run isn't over
/// before Allow, for [`HELD_ALLOW`] at most. No other run waits there.
#[test]
fn dfu_enter_waits_for_allow_in_dfu_mode_and_not_for_good() {
    let app = App::Launcher;
    let enter = Options { stop_in_dfu: true, wait_for_start: true, restart_linux: true, asks_linux_password: true, leaves_recovery: true, reconnects: true, ..Options::default() };
    let (flow, _) = run(app, Flow { options: enter.clone(), ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Dfu)]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", flow.state);
    assert!(!flow.waits_for_allow(), "nothing is held back");
    let (flow, _) = step(app, flow, Event::HeldBack(true));
    assert!(flow.waits_for_allow());
    let (flow, _) = step(app, flow, Event::HeldLong);
    assert!(flow.waits_for_allow() && flow.held_long, "the replug is said, and the wait goes on");
    let (given_up, _) = step(app, flow.clone(), Event::HeldLong);
    assert!(!given_up.waits_for_allow(), "120 s: it ends all the same");
    let (allowed, _) = step(app, flow.clone(), Event::HeldBack(false));
    assert!(!allowed.waits_for_allow() && matches!(allowed.state, State::Found { mode: UsbMode::Dfu, .. }));
    // Who else has it open is the flow's to tell, as before.
    let (used, _) = step(app, allowed, Event::UsedBy(Some((77, "Brave Browser".into()))));
    assert_eq!(used.used_by.as_ref().map(|(_, name)| name.as_str()), Some("Brave Browser"));
    // Not in DFU mode yet: the round's own screens say Allow.
    let (flow, _) = run(app, Flow { options: enter, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Recovery), Event::HeldBack(true)]);
    assert!(!flow.waits_for_allow());
    // A launch in DFU mode goes on by itself.
    let (flow, _) = run(app, Flow { options: Options { wait_for_start: true, ..Options::default() }, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Dfu), Event::HeldBack(true)]);
    assert!(!flow.waits_for_allow());
}
