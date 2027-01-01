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
            from_dfu: false,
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
        // Reaching it and asking what it wants takes its own time: the
        // clock starts when the restart was sent.
        assert_eq!(flow.timer(), None);
        let (same, _) = step(app, flow.clone(), Event::Timeout);
        assert!(same.state == flow.state && !same.linux_stayed);
        let (flow, _) = step(app, flow, Event::LinuxRestartSent);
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
    assert!(flow.timer().is_none(), "sent to the runtime, not yet to Linux");
    let (asked, _) = step(app, flow.clone(), Event::LinuxNeedsPassword { user: Some("tablet".into()) });
    assert!(asked.timer().is_none());
    // A Timeout that was on its way changes nothing there.
    let (same, _) = step(app, asked.clone(), Event::Timeout);
    assert!(same.state == asked.state && !same.linux_stayed);
    let (sent, effects) = run(app, asked, vec![Event::EditLinuxPassword(Secret::new("pw")), Event::Continue]);
    assert!(matches!(acts(&effects)[..], [Effect::RestartLinuxWithPassword { .. }]), "{effects:?}");
    assert!(sent.timer().is_none(), "the password is being tried");
    let (wrong, _) = step(app, sent.clone(), Event::LinuxPasswordRefused);
    assert!(wrong.timer().is_none());
    let (sent, _) = step(app, sent, Event::LinuxRestartSent);
    assert_eq!(sent.timer(), Some(("linux-restart", LINUX_RESTART)));
    let (flow, _) = step(app, flow, Event::LinuxRestartSent);
    let (refused, _) = step(app, flow.clone(), Event::LinuxRefused(LinuxRefusal::NotAllowed, "no".into()));
    assert!(refused.timer().is_none() && !refused.linux_stayed && !refused.linux_restart_sent);
    // Said on another screen, it is nothing's.
    let (elsewhere, _) = step(app, at(State::Found { device: ipad6(), mode: UsbMode::Installed, confirm_skip: false, restart: false }, Some(UsbMode::Installed)), Event::LinuxRestartSent);
    assert!(!elsewhere.linux_restart_sent && elsewhere.timer().is_none());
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

fn systems(dev_orchard: Orchard) -> Vec<System> {
    vec![
        System { id: "omarchy-a".into(), name: "Omarchy A".into(), channels: vec![Offer::new(Channel::Stable, Orchard::Dev), Offer::new(Channel::Dev, dev_orchard)], formerly: Vec::new(), unavailable: Default::default() },
        System { id: "minimal-linux".into(), name: "Minimal Alpine".into(), channels: vec![Offer::new(Channel::Stable, Orchard::Dev)], formerly: Vec::new(), unavailable: Default::default() },
    ]
}

/// What the terminal's install starts with, before part 4's options.
fn installs() -> Options {
    Options { recommend_named: true, wait_for_start: true, settles_storage: true, ..Options::default() }
}

/// 10. The device drops off USB on Found while the ramdisk route's files
/// are under way, and comes back: the flow holds them as under way
/// throughout (the runtime goes by that, and ends no fetch), and asks for
/// nothing twice.
#[test]
fn a_drop_off_leaves_the_ramdisk_files_under_way() {
    let app = App::Installer;
    for options in [installs(), Options { only_room: true, ..installs() }] {
        let (flow, e) = run(app, Flow { options, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
        assert!(fetches(&e).contains(&Asset::Ramdisk) && flow.assets.ramdisk == AssetState::Fetching, "{e:?}");
        let (away, e) = step(app, flow, Event::Detached { id: ipad6().id });
        assert!(matches!(away.state, State::Connect) && away.helper().is_none());
        assert!(fetches(&e).is_empty() && away.assets.ramdisk == AssetState::Fetching);
        for mode in [UsbMode::Normal, UsbMode::Recovery, UsbMode::Dfu] {
            let (back, e) = step(app, away.clone(), seen(ipad6(), mode));
            assert!(fetches(&e).is_empty() && back.assets.ramdisk == AssetState::Fetching, "{mode:?}: {e:?}");
        }
    }
}

/// 10. A channel with another orchard puts the ramdisk route's files
/// back (they are that orchard's): they are asked for again in the same
/// step, as orchard's other parts are.
#[test]
fn another_orchard_fetches_the_ramdisk_files_again() {
    let app = App::Installer;
    let flow = Flow { options: installs(), asks_system: true, ..Flow::new() };
    let (flow, e) = run(app, flow, vec![Event::Started, Event::Systems(systems(Orchard::Version("v9.9.9".into()))), seen(ipad6(), UsbMode::Normal)]);
    assert!(matches!(flow.state, State::ChooseSystem { .. }), "{:?}", flow.state);
    assert!(fetches(&e).contains(&Asset::Ramdisk) && flow.assets.ramdisk == AssetState::Fetching, "{e:?}");
    let (flow, e) = step(app, flow, Event::SetChannel(Channel::Dev));
    assert_eq!(flow.options.orchard, Orchard::Version("v9.9.9".into()));
    assert_eq!(flow.helper(), Some(Helper::Ramdisk));
    let fetched = fetches(&e);
    assert!(fetched.contains(&Asset::Chain) && fetched.contains(&Asset::PlatformLayer) && fetched.contains(&Asset::Ramdisk), "{e:?}");
    assert_eq!(fetched.iter().filter(|a| **a == Asset::Ramdisk).count(), 1);
    assert_eq!(flow.assets.ramdisk, AssetState::Fetching);
    // And back: again.
    let (flow, e) = step(app, flow, Event::SetChannel(Channel::Stable));
    assert!(fetches(&e).contains(&Asset::Ramdisk) && flow.assets.ramdisk == AssetState::Fetching, "{e:?}");
}

/// 10. The same unit turns out to be another board (it says so in DFU
/// mode): the board's files start over, the ramdisk route's among them.
#[test]
fn the_same_unit_as_another_board_fetches_the_ramdisk_files_again() {
    let app = App::Installer;
    let (flow, _) = run(app, Flow { options: installs(), ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
    let (flow, e) = step(app, flow, seen(Device { board: "j72b".into(), ..ipad6() }, UsbMode::Dfu));
    assert_eq!(flow.helper(), Some(Helper::Ramdisk));
    assert!(fetches(&e).contains(&Asset::Chain) && fetches(&e).contains(&Asset::Ramdisk), "{e:?}");
    assert_eq!(flow.assets.ramdisk, AssetState::Fetching);
}

/// 10. Another helper chosen drops them, and nothing brings them back
/// until the ramdisk route is chosen again; the Options alone fetch nothing.
#[test]
fn the_ramdisk_files_follow_the_helper_in_effect() {
    let app = App::Installer;
    let (flow, _) = run(app, Flow { options: installs(), ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
    let (flow, _) = run(app, flow, vec![Event::SetOptions(Options { helper: Some(Helper::Palera1n), ..installs() }), Event::OptionsDone]);
    assert_eq!(flow.assets.ramdisk, AssetState::NotStarted);
    let (flow, e) = run(app, flow, vec![Event::Timeout, Event::Detached { id: ipad6().id }, seen(ipad6(), UsbMode::Normal)]);
    assert!(!fetches(&e).contains(&Asset::Ramdisk) && flow.assets.ramdisk == AssetState::NotStarted);
    let (flow, e) = step(app, flow, Event::SetOptions(Options { helper: Some(Helper::Ramdisk), ..installs() }));
    assert!(fetches(&e).is_empty() && flow.assets.ramdisk == AssetState::NotStarted, "the Options are open: {e:?}");
    let (flow, e) = step(app, flow, Event::OptionsDone);
    assert!(fetches(&e).contains(&Asset::Ramdisk) && flow.assets.ramdisk == AssetState::Fetching, "{e:?}");
}

/// 10. The launcher goes on from recovery mode with the patched iBSS,
/// chosen by the flow itself: the boot files of that start are fetched
/// with it, in place of palera1n's.
#[test]
fn the_launchers_own_choice_of_ibss_fetches_its_boot_files() {
    let app = App::Launcher;
    let mut device = ipad6();
    device.routes.boot = vec![Start::Palera1n, Start::Ibss];
    let (flow, e) = run(app, Flow { options: Options { wait_for_start: true, ..Options::default() }, ..Flow::new() }, vec![Event::Started, seen(device.clone(), UsbMode::Recovery)]);
    assert_eq!((flow.chain(), flow.assets.chain_for), (Some(Start::Palera1n), Some(Some(Start::Palera1n))));
    assert!(fetches(&e).contains(&Asset::Chain));
    assert!(rules::starts_from_recovery_with_ibss(&flow.options, &device, UsbMode::Recovery));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!((flow.options.start, flow.chain()), (Some(Start::Ibss), Some(Start::Ibss)), "{:?}", flow.state);
    assert!(fetches(&e).contains(&Asset::Chain), "{e:?}");
    assert_eq!(flow.assets.chain_for, Some(Some(Start::Ibss)));
}

/// 12. A file fetched ahead that fails while no step waits for it says
/// nothing in the terminal, in whatever state; the window shows it at
/// once, as it did.
#[test]
fn a_file_nothing_waits_for_fails_quietly() {
    let app = App::Installer;
    let failed = |asset| Event::AssetFailed(asset, Cause::Network, "down".into());
    let split = State::Splitting { device: ipad6(), omarchy_gb: 32, link: Link::Up, reopened: false, progress: None };
    let found = State::Found { device: ipad6(), mode: UsbMode::Normal, confirm_skip: false, restart: false };
    let round = State::DfuAgain { device: ipad6(), why: Again::Prepare, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false };
    for state in [found, split, round, State::SplitDone { device: ipad6(), omarchy_gb: 32 }] {
        for asset in [Asset::Chain, Asset::RootImage, Asset::Firmware, Asset::Palera1n, Asset::Overlay, Asset::Ramdisk] {
            let flow = at(state.clone(), Some(UsbMode::Normal));
            assert!(flow.step_waits_for().is_empty(), "{state:?}");
            let (flow, effects) = step(app, flow, failed(asset));
            assert!(effects.is_empty());
            assert_eq!(flow.waited_failure(), None, "{asset:?} on {:?}", flow.state);
            assert_eq!(flow.failed_asset(), None, "said nowhere: {asset:?}");
            assert!(matches!(flow.assets.get(asset), AssetState::Failed(..)));
            // The window: at once, but for the ramdisk route's files.
            let mut window = at(state.clone(), Some(UsbMode::Normal));
            window.options = Options::default();
            let (window, _) = step(app, window, failed(asset));
            assert_eq!(window.failed_asset().map(|(a, ..)| a), (asset != Asset::Ramdisk).then_some(asset), "{asset:?}");
            assert!(window.quiet_failed.is_empty());
        }
    }
}

/// 12. Once a step waits for a file that failed quietly it is fetched
/// again, once; failing then, it is said with Try again, which fetches it
/// once more.
#[test]
fn a_quiet_failure_is_fetched_again_when_a_step_waits_for_it() {
    let app = App::Launcher;
    let failed = || Event::AssetFailed(Asset::Chain, Cause::Network, "down".into());
    let launch = Options { wait_for_start: true, leaves_proxy: true, quiet_fetches: true, ..Options::default() };
    let (flow, _) = run(app, Flow { options: launch, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Dfu)]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }) && flow.assets.get(Asset::Chain) == &AssetState::Fetching, "{:?}", flow.state);
    let (flow, _) = step(app, flow, failed());
    assert_eq!((flow.waited_failure(), &flow.quiet_failed[..]), (None, &[Asset::Chain][..]));
    // Events that leave the step as it is fetch nothing.
    let (flow, effects) = run(app, flow, vec![Event::Timeout, Event::HeldBack(false)]);
    assert!(effects.is_empty() && flow.quiet_failed == [Asset::Chain]);
    // The start: it waits for the boot files.
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(matches!(flow.state, State::Launching { .. }), "{:?}", flow.state);
    assert_eq!(fetches(&effects).iter().filter(|a| **a == Asset::Chain).count(), 1, "{effects:?}");
    assert_eq!((flow.assets.get(Asset::Chain), flow.waited_failure()), (&AssetState::Fetching, None));
    assert!(flow.quiet_failed.is_empty());
    // It fails again, with the start waiting: the person's.
    let (flow, effects) = step(app, flow, failed());
    assert!(effects.is_empty() && flow.quiet_failed.is_empty());
    assert_eq!(flow.waited_failure(), Some((Asset::Chain, Cause::Network, "down")));
    let (flow, effects) = step(app, flow, Event::RetryAssets);
    assert_eq!(fetches(&effects), [Asset::Chain]);
    assert_eq!(flow.waited_failure(), None);
    let (flow, _) = step(app, flow, Event::AssetReady(Asset::Chain));
    assert_eq!(flow.assets.get(Asset::Chain), &AssetState::Ready);
}

/// 12. A file of a route not taken never shows: the overlay failed, and
/// the run goes by the ramdisk route to the install.
#[test]
fn a_failed_file_of_a_route_not_taken_is_never_said() {
    let app = App::Installer;
    let wait = State::WaitingForIpados { device: ipad6(), slow: false };
    let flow = at(wait, Some(UsbMode::Dfu));
    assert_eq!(flow.helper(), Some(Helper::Ramdisk));
    assert_eq!(flow.step_waits_for(), [Asset::Palera1n, Asset::Ramdisk]);
    let (flow, _) = step(app, flow, Event::AssetFailed(Asset::Overlay, Cause::Other, "no".into()));
    assert_eq!(flow.waited_failure(), None);
    // The tools it does wait for.
    let (tools, _) = step(app, flow.clone(), Event::AssetFailed(Asset::Palera1n, Cause::Network, "down".into()));
    assert_eq!(tools.waited_failure().map(|(a, ..)| a), Some(Asset::Palera1n));
    assert!(tools.quiet_failed == [Asset::Overlay]);
    // The ramdisk's own files: its start fetches what it lacks, and says
    // itself why it can't. Never an asset's error, in either program.
    let (files, _) = step(app, flow, Event::AssetFailed(Asset::Ramdisk, Cause::Network, "down".into()));
    assert_eq!((files.waited_failure(), files.failed_asset()), (None, None));
    let (files, _) = step(app, files, Event::AssetReady(Asset::Palera1n));
    assert_eq!(files.start_waits_for(), Some(Asset::Ramdisk), "the start still shows what it waits for");
}

/// 12. The install waits for the system's files: a failure there is said,
/// and one that failed quietly before is tried once more first.
#[test]
fn the_install_says_a_failed_file_it_waits_for() {
    let app = App::Installer;
    let found = State::Found { device: ipad6(), mode: UsbMode::PwnedDfu, confirm_skip: false, restart: false };
    let (flow, _) = step(app, at(found, Some(UsbMode::PwnedDfu)), Event::AssetFailed(Asset::RootImage, Cause::Network, "down".into()));
    assert_eq!(flow.waited_failure(), None);
    let form = State::CreateAccount { device: ipad6(), account: account(), env: None, erase_approved: false, slow: false };
    let (flow, effects) = step(app, Flow { state: form, ..flow }, Event::Timeout);
    assert_eq!(fetches(&effects).iter().filter(|a| **a == Asset::RootImage).count(), 1, "tried again as the install comes to wait for it: {effects:?}");
    assert_eq!(flow.assets.get(Asset::RootImage), &AssetState::Fetching);
    let (flow, _) = step(app, flow, Event::AssetFailed(Asset::RootImage, Cause::Network, "down".into()));
    assert_eq!(flow.waited_failure().map(|(a, ..)| a), Some(Asset::RootImage));
    assert_eq!(flow.failed_asset().map(|(a, ..)| a), Some(Asset::RootImage));
}

/// 13. What a fetch reports counts for the asking it answers: the root of
/// the system chosen before, finished a moment after another was chosen,
/// doesn't mark the new one's as here.
#[test]
fn a_late_answer_of_a_fetch_counts_for_no_later_asking() {
    let app = App::Installer;
    let flow = Flow { options: installs(), asks_system: true, ..Flow::new() };
    let (flow, _) = run(app, flow, vec![Event::Started, Event::Systems(systems(Orchard::Dev)), seen(ipad6(), UsbMode::Normal)]);
    assert_eq!(flow.assets.root_image, AssetState::Fetching);
    let first = flow.assets.asked(Asset::RootImage);
    assert!(first > 0);
    let (flow, e) = step(app, flow, Event::SelectSystem(1));
    assert!(fetches(&e).contains(&Asset::RootImage), "{e:?}");
    let second = flow.assets.asked(Asset::RootImage);
    assert_eq!(second, first + 1);
    // The first system's root, ready or failed: for nothing.
    let (flow, _) = step(app, flow, Event::AssetReadyAt(Asset::RootImage, first));
    assert_eq!(flow.assets.root_image, AssetState::Fetching);
    let (flow, _) = step(app, flow, Event::AssetFailedAt(Asset::RootImage, first, Cause::Network, "down".into()));
    assert_eq!(flow.assets.root_image, AssetState::Fetching);
    // The one asked for now.
    let (failed, _) = step(app, flow.clone(), Event::AssetFailedAt(Asset::RootImage, second, Cause::Network, "down".into()));
    assert!(matches!(failed.assets.root_image, AssetState::Failed(Cause::Network, _)));
    let (flow, _) = step(app, flow, Event::AssetReadyAt(Asset::RootImage, second));
    assert_eq!(flow.assets.root_image, AssetState::Ready);
    // Every fetch that goes out is counted, and no other asset's.
    let (again, e) = step(app, flow.clone(), Event::SelectSystem(0));
    assert_eq!(again.assets.asked(Asset::RootImage), second + u32::from(fetches(&e).contains(&Asset::RootImage)));
    assert_eq!(again.assets.asked(Asset::Firmware), flow.assets.asked(Asset::Firmware));
}

/// 13. The ramdisk route's tools go by the chip: gaster where the patched
/// iBSS starts the ramdisk, palera1n where Pongo does, and both only
/// while the runtime hasn't said which boards go which way.
#[test]
fn the_ramdisk_route_fetches_the_tools_its_start_runs() {
    use assets::Tool;
    let app = App::Installer;
    let tools = |through_pongo: Option<Vec<String>>, start| {
        let flow = Flow { options: Options { start, ..installs() }, ramdisk_through_pongo: through_pongo, ..Flow::new() };
        let (flow, _) = run(app, flow, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
        assert_eq!(flow.helper(), Some(Helper::Ramdisk));
        flow.tools(app)
    };
    // By iBSS, and the install's start by iBSS too: gaster alone.
    assert_eq!(tools(Some(Vec::new()), None), [Tool::Gaster]);
    // Through Pongo: palera1n, and gaster for the install's start by iBSS.
    assert_eq!(tools(Some(vec!["j71b".into()]), None), [Tool::Palera1n { two: false }, Tool::Gaster]);
    assert_eq!(tools(Some(vec!["j71b".into()]), Some(Start::Palera1n)), [Tool::Palera1n { two: false }]);
    // By iBSS with palera1n as the install's start: both, each for its own.
    assert_eq!(tools(Some(Vec::new()), Some(Start::Palera1n)), [Tool::Gaster, Tool::Palera1n { two: false }]);
    // Not told: both.
    assert_eq!(tools(None, None), [Tool::Palera1n { two: false }, Tool::Gaster]);
}

/// The Fire TV Stick as the flow's tests have it.
fn tank() -> Device {
    Device { id: DeviceId("me-1f2e".into()), board: "tank".into(), name: "Fire TV Stick (2nd generation)".into(), model: Model::FireTvStick, sequence: Sequence::Cable, routes: Routes::default(), arm: true, whole_device: true, os: OsVersion::Unknown, ..ipad6() }
}

/// 13. A device no start of ours takes (the Fire TV Stick) fetches no
/// boot files and no tools; nothing waits for them either.
#[test]
fn a_device_without_a_start_fetches_no_boot_files_and_no_tools() {
    for app in [App::Installer, App::Launcher] {
        let (flow, e) = run(app, Flow { options: installs(), ..Flow::new() }, vec![Event::Started, seen(tank(), UsbMode::Dfu)]);
        assert_eq!(flow.chain(), None, "{app:?} {:?}", flow.state);
        assert!(flow.tools(app).is_empty());
        let fetched = fetches(&e);
        // The launcher fetches for no start in particular before a device
        // is there (once); with the stick known, nothing more.
        let before_device = fetches(&step(app, Flow { options: installs(), ..Flow::new() }, Event::Started).1);
        let with_device: Vec<Asset> = fetched[before_device.len()..].to_vec();
        assert!(!with_device.contains(&Asset::Chain) && !with_device.contains(&Asset::Palera1n), "{app:?}: {with_device:?}");
        if app == App::Installer {
            assert_eq!((&flow.assets.chain, &flow.assets.palera1n), (&AssetState::Ready, &AssetState::Ready), "nothing to wait for");
            assert!(with_device.contains(&Asset::PlatformLayer), "its board's files are fetched: {with_device:?}");
        }
    }
}

/// 13. `orchard dfu enter` starts nothing in DFU mode: it fetches neither
/// the boot files nor the tools of a start.
#[test]
fn dfu_enter_fetches_nothing_a_start_sends() {
    let options = Options { stop_in_dfu: true, wait_for_start: true, restart_linux: true, asks_linux_password: true, leaves_recovery: true, ..Options::default() };
    let (flow, e) = run(App::Launcher, Flow { options, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
    assert_eq!(fetches(&e), []);
    assert_eq!((&flow.assets.chain, &flow.assets.palera1n), (&AssetState::Ready, &AssetState::Ready));
    // A launch does, as before.
    let (_, e) = run(App::Launcher, Flow { options: Options { wait_for_start: true, ..Options::default() }, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
    assert!(fetches(&e).contains(&Asset::Chain) && fetches(&e).contains(&Asset::Palera1n), "{e:?}");
}

/// Recheck 2 (in place of 13's "given back on Found"). The device picked
/// among several stays the run's when it goes off USB, on Found too: the
/// run waits for it and takes no other, the flow says which one it waits
/// for, and only the person gives it back.
#[test]
fn a_picked_device_stays_the_runs_until_the_person_chooses_again() {
    let app = App::Installer;
    let other = Device { id: DeviceId("0x9999".into()), ..ipad6() };
    let (flow, _) = run(app, started(), vec![seen(ipad6(), UsbMode::Recovery), seen(other.clone(), UsbMode::Normal)]);
    assert!(matches!(flow.state, State::Several { .. }), "{:?}", flow.state);
    assert_eq!(flow.awaits_chosen(), None);
    let (flow, _) = step(app, flow, Event::ChooseDevice(ipad6().id));
    assert_eq!(flow.chosen, Some(ipad6().id));
    assert!(matches!(&flow.state, State::Found { device, .. } if device.id == ipad6().id));
    assert_eq!(flow.awaits_chosen(), None, "it is there");
    // ChooseAgain is for the wait alone.
    let (same, _) = step(app, flow.clone(), Event::ChooseAgain);
    assert_eq!(same.chosen, Some(ipad6().id));
    // It restarts (off USB for the seconds that takes), or is replugged.
    let (flow, _) = step(app, flow, Event::Detached { id: ipad6().id });
    assert!(matches!(flow.state, State::Connect), "{:?}", flow.state);
    assert_eq!(flow.chosen, Some(ipad6().id));
    assert_eq!(flow.awaits_chosen().map(|d| d.name.as_str()), Some("iPad (6th generation)"));
    // The other one is not taken in its place, whatever is told of it.
    let (flow, effects) = run(app, flow, vec![Event::Others(vec![]), seen(other.clone(), UsbMode::Normal), seen(other.clone(), UsbMode::Dfu)]);
    assert!(matches!(flow.state, State::Connect) && acts(&effects).is_empty(), "{:?}", flow.state);
    // The picked one is back: found again, in whatever mode.
    let (back, _) = step(app, flow.clone(), seen(ipad6(), UsbMode::Normal));
    assert!(matches!(&back.state, State::Found { device, mode: UsbMode::Normal, .. } if device.id == ipad6().id), "{:?}", back.state);
    assert_eq!((back.chosen.clone(), back.awaits_chosen()), (Some(ipad6().id), None));
    // The person chooses again: the run is for whichever device is there.
    let (flow, _) = step(app, flow, Event::ChooseAgain);
    assert_eq!((flow.chosen.clone(), flow.awaits_chosen(), flow.beside.len()), (None, None, 0));
    let (flow, _) = step(app, flow, seen(other.clone(), UsbMode::Normal));
    assert!(matches!(&flow.state, State::Found { device, .. } if device.id == other.id), "{:?}", flow.state);
}

/// Recheck 2. Through its round the picked device is the run's whatever
/// it does, as before.
#[test]
fn a_picked_device_stays_the_runs_through_its_round() {
    let app = App::Installer;
    let other = Device { id: DeviceId("0x9999".into()), ..ipad6() };
    let (flow, _) = run(app, started(), vec![seen(ipad6(), UsbMode::Normal), seen(other, UsbMode::Normal), Event::ChooseDevice(ipad6().id)]);
    let round = Flow { state: State::DfuAgain { device: ipad6(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: false, by_hand: false, started: true }, ..flow };
    let (round, _) = run(app, round, vec![Event::Detached { id: ipad6().id }, seen(ipad6(), UsbMode::Recovery), Event::Detached { id: ipad6().id }]);
    assert_eq!(round.chosen, Some(ipad6().id));
    assert_eq!(round.awaits_chosen(), None, "the round's own screens say where it is");
}

// ---- 19. Every state x every USB event ----

fn layout() -> Layout {
    Layout { total_gb: 128, ipados_gb: 96, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }
}

/// The states a run can be in with a device, each with the mode the
/// device is in there (None: off USB).
fn states() -> Vec<(&'static str, State, Option<UsbMode>)> {
    use UsbMode::*;
    let d = ipad6;
    let record = SplitRecord { running: true, interrupted: false, approved_apfs_bytes: 96_000_000_000, splittable_bytes: 128_000_000_000, apfs_bytes: 120_000_000_000, step: None, restarts: 0, route: None };
    let round = |why, seen, awaits_start, by_hand, started| State::DfuAgain { device: d(), why, seen, recovery: None, again: false, awaits_start, by_hand, started };
    let guided = |phase, started| State::DfuAgain { device: d(), why: Again::Install, seen: Some(Recovery), recovery: Some(recovery::Run { device: d(), phase }), again: false, awaits_start: false, by_hand: false, started };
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
        ("SplitInterrupted", State::SplitInterrupted { device: d(), record }, Some(Normal)),
        ("Round/Install/awaits", round(Again::Install, Some(Normal), true, false, false), Some(Normal)),
        ("Round/Install/started", round(Again::Install, Some(Normal), false, false, true), Some(Normal)),
        ("Round/Install/guided-hold", guided(recovery::Phase::Hold, true), Some(Recovery)),
        ("Round/Install/guided-ready", guided(recovery::Phase::ready(), false), Some(Recovery)),
        ("Round/Install/by-hand", round(Again::Install, Some(Normal), false, true, false), Some(Normal)),
        ("Round/Prepare/awaits", round(Again::Prepare, Some(Normal), true, false, false), Some(Normal)),
        ("Round/Retry/off-usb", round(Again::Retry, None, false, false, false), None),
        ("Round/Install/linux/awaits", round(Again::Install, Some(Installed), true, false, false), Some(Installed)),
        ("Round/Install/linux/started", round(Again::Install, Some(Installed), false, false, true), Some(Installed)),
        ("Round/Install/linux/reaching", round(Again::Install, Some(Installed), false, false, true), Some(Installed)),
        ("CreateAccount/starting", State::CreateAccount { device: d(), account: account(), env: None, erase_approved: false, slow: false }, Some(Dfu)),
        ("CreateAccount/env", State::CreateAccount { device: d(), account: account(), env: Some(layout()), erase_approved: false, slow: false }, Some(Install)),
        ("NotPrepared", State::NotPrepared { device: d(), env: Some(Layout { ipados_gb: 128, ..layout() }) }, Some(Install)),
        ("Installing", State::Installing { device: d(), percent: 3, link: Link::Up, streamed: false, step: None }, Some(Install)),
        ("Installing/streamed", State::Installing { device: d(), percent: 100, link: Link::Up, streamed: true, step: None }, Some(Install)),
        ("InstallFailed", State::InstallFailed { device: d() }, Some(Install)),
        ("Starting", State::Starting { device: d(), title: "Omarchy A".into() }, Some(Install)),
        ("Launching", State::Launching { device: d() }, Some(Dfu)),
        ("ChooseEntry", State::ChooseEntry { device: d(), entries: entries(), selected: 0 }, Some(M1n1)),
        ("NothingInstalled", State::NothingInstalled { device: d() }, Some(M1n1)),
    ]
}

/// What USB and the runtime's clocks can say in any state.
fn usb_events() -> Vec<(String, Vec<Event>)> {
    use UsbMode::*;
    let id = ipad6().id;
    let mut events: Vec<(String, Vec<Event>)> = vec![
        ("as it is".into(), vec![]),
        ("Detached".into(), vec![Event::Detached { id: id.clone() }]),
        ("Detached, Timeout, AwayLong".into(), vec![Event::Detached { id: id.clone() }, Event::Timeout, Event::AwayLong]),
        ("Timeout".into(), vec![Event::Timeout]),
        ("ChainFailed".into(), vec![Event::ChainFailed("no".into())]),
        ("HeldBack".into(), vec![Event::HeldBack(true)]),
        ("HeldBack, HeldLong, HeldLong".into(), vec![Event::HeldBack(true), Event::HeldLong, Event::HeldLong]),
        ("CompanionLost".into(), vec![Event::CompanionLost]),
        ("RecoveryFailed".into(), vec![Event::RecoveryFailed("locked".into())]),
        ("Usbmuxd".into(), vec![Event::Usbmuxd(Some(Usbmuxd { installed: true, command: None }))]),
    ];
    for mode in [Normal, Recovery, Dfu, PwnedDfu, Install, Installed, Pongo, M1n1] {
        events.push((format!("Attached({mode:?})"), vec![seen(ipad6(), mode)]));
        events.push((format!("Detached, Attached({mode:?})"), vec![Event::Detached { id: id.clone() }, seen(ipad6(), mode)]));
        // A start that fails with the device left there.
        events.push((format!("Attached({mode:?}), ChainFailed"), vec![seen(ipad6(), mode), Event::ChainFailed("no".into())]));
    }
    events.push(("another device".into(), vec![seen(Device { id: DeviceId("beef".into()), ..ipad6() }, Normal)]));
    events
}

/// How a state leads on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Way {
    /// A key of the person's changes it, or begins work.
    Key,
    /// One of the flow's timers runs.
    Timer,
    /// The runtime is at work for it and reports the end, a failure included.
    Work,
    /// Only a hand on the device leads on, and the screen says which.
    Hand,
    /// The run is over there: the screen says what it found, and leaving
    /// is all that is left.
    Over,
}

/// What a key can move: the screen's state, the buttons' countdown, and
/// the questions over a screen.
fn asked(flow: &Flow) -> (State, Option<recovery::Hand>, [bool; 5], bool) {
    let questions = [flow.confirming_split, flow.confirming_whole, flow.confirming_a11, flow.confirming_snapshot, flow.confirming_restart];
    (flow.state.clone(), flow.hand, questions, flow.linux_password.is_some())
}

/// A key of the program's leads on: it changes the screen, opens a
/// question, begins the countdown, or sends the device something.
fn key_leads_on(app: App, flow: &Flow) -> bool {
    let keys = [Event::Continue, Event::Retry, Event::Skip, Event::MakeRoom, Event::StartSystem, Event::Approve(true), Event::UseWholeIpad];
    keys.into_iter().any(|key| {
        let (after, effects) = step(app, flow.clone(), key);
        asked(&after) != asked(flow) || !acts(&effects).is_empty()
    })
}

/// The runtime's work that ends by itself with an event, by the state it
/// runs in; `started`: what this step sent out.
fn at_work(flow: &Flow, started: &[Effect]) -> bool {
    match &flow.state {
        // The helper app is signed and put on the device: HelperInstalled,
        // HelperNeedsSignIn or HelperFailed.
        State::HelperInstalling { .. } => true,
        // The split runs with the helper answering: its progress and end.
        State::Splitting { link: Link::Up, .. } => true,
        // The install writes: its progress and end; the worker's own
        // time limits end a stream that stopped.
        State::Installing { .. } => true,
        // m1n1 is sent and the entries read (30 s at most, then
        // ChainFailed), or an entry was told to start (EntryStarted).
        State::Launching { .. } | State::Starting { .. } => true,
        // The restart into recovery mode went out to iOS: it leaves USB
        // within seconds, or lockdown's refusal comes back (RecoveryFailed).
        // (A running Linux has its timer, LINUX_RESTART.)
        State::DfuAgain { seen: Some(UsbMode::Normal), started: true, recovery: None, .. } => true,
        // Linux is being reached for its restart: the runtime says that
        // it was sent (the timer runs from there), that a password is
        // wanted, or why it can't be done.
        State::DfuAgain { seen: Some(UsbMode::Installed), started: true, recovery: None, by_hand: false, .. } if !flow.linux_restart_sent => true,
        // A restart, a start or a question that this step sent to the
        // device: each reports (RecoveryFailed, ChainFailed, the Linux
        // events) or shows as a change on USB.
        _ => started.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartFromRecovery(_) | Effect::RestartIpad | Effect::BootInstallEnv(_) | Effect::BootIpadosWithOverlay(_) | Effect::ListEntries(_))),
    }
}

/// The waits that only a hand on the device ends. Each is a screen that
/// says what to do, and takes every mode the device then shows up in.
fn by_hand(flow: &Flow) -> Option<&'static str> {
    match &flow.state {
        State::Connect => Some("plug a device in"),
        State::Several { .. } => Some("unplug the others (or pick one, where the program asks)"),
        State::Unsupported { .. } => Some("another device"),
        State::Found { restart: true, .. } => Some("restart it normally, as the screen says"),
        State::Found { device, mode, .. } if !rules::found(App::Installer, &flow.options, device, *mode, false).can_continue => Some("what Found says for this mode: restart it, or its version isn't taken"),
        State::Found { device, mode, .. } if !rules::found(App::Launcher, &flow.options, device, *mode, false).can_continue => Some("what Found says for this mode"),
        // On its way between two modes, or unplugged: USB says where it is.
        State::DfuAgain { seen: None, .. } => Some("off USB during a round: it shows up again, or is plugged in"),
        // The helper app goes onto a running iOS alone: Try again acts
        // once the device is back in it.
        State::HelperInstallFailed { .. } if flow.at.as_ref().is_none_or(|(_, mode)| *mode != UsbMode::Normal) => Some("back into iOS, where Try again puts the helper app on it"),
        State::WaitPwned { .. } => Some("the person's board brings it into pwned DFU mode"),
        State::Splitting { link: Link::Lost, .. } => Some("plug it in again: the split goes on by itself on the device"),
        State::HelperSteps { .. } => Some("open the helper app on the device"),
        State::SplitInterrupted { .. } => Some("open the helper app again"),
        State::DownloadSteps { .. } => Some("the steps into download mode"),
        _ => None,
    }
}

/// A state without its device, for a line of the test's report.
fn shape(state: &State) -> String {
    match state {
        State::DfuAgain { why, seen, recovery, awaits_start, by_hand, started, .. } => {
            format!("DfuAgain({why:?}, seen {seen:?}, run {:?}, awaits {awaits_start}, by hand {by_hand}, started {started})", recovery.as_ref().map(|run| &run.phase))
        }
        State::Found { mode, restart, .. } => format!("Found({mode:?}, restart {restart})"),
        other => format!("{other:?}").chars().take_while(|c| c.is_alphanumeric()).collect(),
    }
}

fn way(app: App, flow: &Flow, started: &[Effect]) -> Option<Way> {
    if key_leads_on(app, flow) {
        return Some(Way::Key);
    }
    if flow.timer().is_some() || flow.away_timer().is_some() {
        return Some(Way::Timer);
    }
    if at_work(flow, started) {
        return Some(Way::Work);
    }
    if matches!(flow.state, State::NothingInstalled { .. }) {
        return Some(Way::Over);
    }
    by_hand(flow).map(|_| Way::Hand)
}

/// 19. Every state, after everything USB and the clocks can say in it,
/// leads on: by a key, by one of the flow's timers, by work of the
/// runtime that reports its end (`at_work`), or by a hand on the device
/// where the screen says so (the waits named in `by_hand`); or the run is
/// over there. Nothing waits for good without one of them.
#[test]
fn every_state_leads_on_after_every_usb_event() {
    leads_on_with(&|_| {});
}

/// The same for a release of each kind a system may declare: no account,
/// USB debugging as the way in, its own kernel, and all three (Android).
#[test]
fn every_state_leads_on_for_a_release_of_each_kind() {
    let kinds: [fn(&mut ReleaseInfo); 4] = [
        |r| r.no_account = true,
        |r| r.access = WayIn::Adb,
        |r| r.own_kernel = true,
        |r| (r.no_account, r.access, r.own_kernel) = (true, WayIn::Adb, true),
    ];
    for kind in kinds {
        leads_on_with(&|flow| kind(flow.release.as_mut().expect("a release")));
    }
}

fn leads_on_with(with: &dyn Fn(&mut Flow)) {
    let mut stuck = Vec::new();
    let mut counted = std::collections::BTreeMap::new();
    for app in [App::Installer, App::Launcher] {
        for helper in [None, Some(Helper::Ramdisk), Some(Helper::Dopamine)] {
            if app == App::Launcher && helper.is_some() {
                continue;
            }
            for (name, state, mode) in states() {
                let launchers = matches!(state, State::Launching { .. } | State::ChooseEntry { .. } | State::NothingInstalled { .. } | State::Starting { .. });
                let installers = matches!(
                    state,
                    State::HelperInstalling { .. } | State::HelperInstallFailed { .. } | State::HelperSteps { .. } | State::WaitingForIpados { .. } | State::ChooseSplit { .. } | State::Splitting { .. } | State::SplitDone { .. } | State::SplitInterrupted { .. } | State::CreateAccount { .. } | State::NotPrepared { .. } | State::Installing { .. } | State::InstallFailed { .. }
                );
                if (app == App::Installer && launchers) || (app == App::Launcher && installers) {
                    continue;
                }
                for (said, events) in usb_events() {
                    let mut flow = at(state.clone(), mode);
                    flow.options.helper = helper;
                    flow.companion = true;
                    with(&mut flow);
                    // (The round that told Linux to restart: it was sent.)
                    flow.linux_restart_sent = name == "Round/Install/linux/started";
                    let (flow, effects) = run(app, flow, events);
                    if effects.contains(&Effect::Quit) {
                        continue;
                    }
                    match way(app, &flow, &acts(&effects)) {
                        Some(way) => *counted.entry(way).or_insert(0u32) += 1,
                        None => stuck.push(format!("{app:?} {helper:?} | {name} | {said} => {} at {:?}", shape(&flow.state), flow.at.as_ref().map(|(_, mode)| *mode))),
                    }
                }
            }
        }
    }
    assert!(stuck.is_empty(), "{} wait for good:\n{}", stuck.len(), stuck.join("\n"));
    // Every kind of way occurs: the test looks at what it says it does.
    assert_eq!(counted.len(), 5, "{counted:?}");
}

// ---- The recheck's points ----

fn silent_at(dropped: bool) -> Event {
    Event::Silent(Some(SilentAt { port: "0x1130000".into(), product: Some("iPhone".into()), dropped }))
}

/// The terminal's install, started, with no device yet.
fn started() -> Flow {
    let mut flow = Flow { options: terminal(), ..Flow::new() };
    flow.system_chosen = true;
    flow.release = Some(ReleaseInfo { name: "Omarchy A".into(), ..Default::default() });
    step(App::Installer, flow, Event::Started).0
}

fn reconnects(effects: &[Effect]) -> usize {
    effects.iter().filter(|e| matches!(e, Effect::Reconnect { .. })).count()
}

/// Recheck 1. A reconnect that doesn't help is done once. The hub takes
/// the port off USB for it and the runtime sees nothing silent for a
/// look: the entry stays while the reconnect runs, its end is heard, and
/// nothing is tried again while usbmuxd stays without the device.
#[test]
fn a_reconnect_that_doesnt_help_is_not_done_again() {
    let app = App::Installer;
    let ended = |back| Event::ReconnectEnded { port: "0x1130000".into(), back };
    let (flow, effects) = run(app, started(), vec![silent_at(false), silent_at(true)]);
    assert_eq!(reconnects(&effects), 1);
    let (flow, effects) = run(app, flow, vec![Event::Silent(None)]);
    assert!(effects.is_empty());
    assert_eq!(flow.silent.as_ref().map(|s| s.what), Some(Silent::Reconnecting), "the port is off for the reconnect");
    let (mut flow, _) = step(app, flow, ended(false));
    assert_eq!(flow.silent.as_ref().map(|s| (s.what, s.tried)), Some((Silent::Replug, true)));
    // Given up on, look after look; lost sight of in between; given up on again.
    let mut again = 0;
    for _ in 0..5 {
        let (next, effects) = run(app, flow, vec![silent_at(true), Event::Silent(None), silent_at(true)]);
        again += reconnects(&effects);
        assert!(next.silent.as_ref().is_some_and(|s| s.what != Silent::Reconnecting && s.tried), "{:?}", next.silent);
        flow = next;
    }
    assert_eq!(again, 0);
    assert_eq!(flow.reconnect_tried, ["0x1130000"]);
    // Another port's device is its own matter.
    let (other, effects) = step(app, flow.clone(), Event::Silent(Some(SilentAt { port: "0x2".into(), product: None, dropped: true })));
    assert_eq!((reconnects(&effects), other.reconnect_tried.len()), (1, 2));
    // usbmuxd lists it again (it was replugged): the next time it gives
    // up is tried once more.
    let (flow, effects) = run(app, flow, vec![silent_at(false), silent_at(true)]);
    assert_eq!(reconnects(&effects), 1);
    // And one that came back is tried anew when given up on later.
    let (flow, effects) = run(app, flow, vec![ended(true), silent_at(true)]);
    assert_eq!(reconnects(&effects), 1);
    assert_eq!(flow.silent.as_ref().map(|s| s.what), Some(Silent::Reconnecting));
}

/// Recheck 1. Lost sight of outside a reconnect, the entry goes as
/// before; and once the flow works on a device, also during one.
#[test]
fn a_silent_device_out_of_sight_is_kept_only_while_it_is_reconnected() {
    let app = App::Installer;
    let (unlock, _) = run(app, started(), vec![silent_at(false), Event::Silent(None)]);
    assert_eq!(unlock.silent, None);
    let (flow, _) = run(app, started(), vec![silent_at(false), silent_at(true)]);
    let (found, _) = run(app, flow, vec![seen(ipad6(), UsbMode::Normal), Event::Silent(None)]);
    assert_eq!(found.silent, None, "a device answered: the flow is on it");
}

/// Recheck 3. A reconnect that was not done (another orchard works on the
/// device) ends the entry without a word to the person, and is not asked
/// for again while usbmuxd stays without the device.
#[test]
fn a_reconnect_that_was_skipped_asks_nothing_of_the_person() {
    let app = App::Installer;
    let (flow, effects) = run(app, started(), vec![silent_at(false), silent_at(true)]);
    assert_eq!(reconnects(&effects), 1);
    let (flow, effects) = step(app, flow, Event::ReconnectSkipped { port: "0x1130000".into() });
    assert!(effects.is_empty());
    assert_eq!(flow.silent, None);
    assert!(flow.reconnect_tried.is_empty(), "nothing was done: not tried");
    // While the other holds the device the runtime tells of nothing there.
    // Told of again (it is free): done once, and not again when it didn't help.
    let (flow, effects) = run(app, flow, vec![Event::Silent(None), silent_at(true)]);
    assert_eq!(reconnects(&effects), 1);
    let (flow, effects) = run(app, flow, vec![Event::ReconnectEnded { port: "0x1130000".into(), back: false }, Event::Silent(None), silent_at(true), silent_at(true)]);
    assert_eq!(reconnects(&effects), 0);
    assert!(flow.silent.as_ref().is_some_and(|s| s.what != Silent::Reconnecting && s.tried));
    // Another port's is not this one's.
    let (flow, _) = run(app, started(), vec![silent_at(false), silent_at(true), Event::ReconnectSkipped { port: "0x2".into() }]);
    assert_eq!(flow.silent.as_ref().map(|s| s.what), Some(Silent::Reconnecting));
}

/// Recheck 4. With the terminal's options off (the window), the two new
/// arms are not there: Start on a round whose device sits in pwned DFU
/// mode leaves the round as it was, and a Linux that keeps running has no
/// timer and no turn into the buttons' run.
#[test]
fn the_window_keeps_its_round_in_pwned_dfu_mode_and_its_wait_for_linux() {
    for app in [App::Installer, App::Launcher] {
        let mut flow = Flow::new();
        flow.at = Some((ipad6().id, UsbMode::PwnedDfu));
        flow.state = State::DfuAgain { device: ipad6(), why: Again::Retry, seen: Some(UsbMode::PwnedDfu), recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
        assert!(!flow.tries_again(app));
        let (next, effects) = step(app, flow.clone(), Event::Continue);
        assert!(next.state == flow.state && acts(&effects).is_empty(), "{app:?}: {:?} {effects:?}", next.state);
        let mut flow = Flow::new();
        flow.at = Some((ipad6().id, UsbMode::Installed));
        flow.state = State::DfuAgain { device: ipad6(), why: Again::Install, seen: Some(UsbMode::Installed), recovery: None, again: false, awaits_start: false, by_hand: false, started: true };
        let (flow, _) = step(app, flow, Event::LinuxRestartSent);
        assert_eq!(flow.timer(), None);
        let (next, effects) = step(app, flow.clone(), Event::Timeout);
        assert!(next.state == flow.state && !next.linux_stayed && acts(&effects).is_empty());
    }
}

/// 8. The helper's start got into pwned DFU mode and failed later: the
/// round is left there, where "Try again" starts nothing (`tries_again`
/// is false). For the terminal it is the buttons' run, with Start for
/// their countdown; so is a helper's round whose device shows up there.
/// The window's round is as it was.
#[test]
fn a_helpers_round_left_in_pwned_dfu_mode_is_the_buttons_run() {
    let app = App::Installer;
    let waiting = || State::WaitingForIpados { device: ipad6(), slow: false };
    let (flow, effects) = run(app, at(waiting(), Some(UsbMode::Dfu)), vec![seen(ipad6(), UsbMode::PwnedDfu), Event::ChainFailed("the ramdisk didn't answer".into())]);
    assert!(acts(&effects).is_empty(), "{effects:?}");
    assert!(matches!(flow.state, State::DfuAgain { why: Again::RetryPrepare, seen: Some(UsbMode::PwnedDfu), by_hand: true, awaits_start: false, recovery: None, .. }), "{:?}", flow.state);
    assert!(!flow.tries_again(app) && flow.hand_waits());
    let (counting, effects) = step(app, flow.clone(), Event::Continue);
    assert!(acts(&effects).is_empty() && counting.hand.is_some_and(|hand| hand.running()));
    assert!(counting.timer().is_some(), "each step has its time");
    // Out by the buttons: DFU mode starts the helper again.
    let (again, effects) = run(app, counting, vec![Event::Detached { id: ipad6().id }, seen(ipad6(), UsbMode::Dfu)]);
    assert!(matches!(again.state, State::WaitingForIpados { .. }), "{:?}", again.state);
    assert!(effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))), "{effects:?}");
    // Showing up there during a helper's round: the same.
    let round = State::DfuAgain { device: ipad6(), why: Again::Prepare, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (shown, _) = step(app, at(round, None), seen(ipad6(), UsbMode::PwnedDfu));
    assert!(matches!(shown.state, State::DfuAgain { seen: Some(UsbMode::PwnedDfu), by_hand: true, .. }) && shown.hand_waits(), "{:?}", shown.state);
    // An install's round there starts by Start, as before (finding 1).
    let (install, _) = run(app, at(State::CreateAccount { device: ipad6(), account: account(), env: None, erase_approved: false, slow: false }, Some(UsbMode::Dfu)), vec![seen(ipad6(), UsbMode::PwnedDfu), Event::ChainFailed("no".into())]);
    assert!(matches!(install.state, State::DfuAgain { why: Again::Retry, by_hand: false, .. }) && install.tries_again(app), "{:?}", install.state);
    // The window.
    let mut window = at(waiting(), Some(UsbMode::Dfu));
    window.options = Options::default();
    let (window, _) = run(app, window, vec![seen(ipad6(), UsbMode::PwnedDfu), Event::ChainFailed("no".into())]);
    assert!(matches!(window.state, State::DfuAgain { why: Again::RetryPrepare, seen: Some(UsbMode::PwnedDfu), by_hand: false, .. }), "{:?}", window.state);
}

/// 9. A partition after iPadOS is shown by its system's name where the
/// list or the release says it, the boot partition is marked as a
/// helper, and any other label stays as it is.
#[test]
fn a_partition_is_named_as_its_system_where_that_is_known() {
    let part = |name: &str, filesystem: &str| Partition { name: name.into(), filesystem: filesystem.into(), gb: 31 };
    let shown = |flow: &Flow, name: &str| flow.shown(&part(name, "ext4"));
    let named = |name: &str| PartitionShown { name: name.into(), system: true, helper: false };
    let label = |name: &str| PartitionShown { name: name.into(), system: false, helper: false };
    // Nothing known: every label as it is.
    let nothing = Flow::new();
    assert_eq!(shown(&nothing, "omarchy-a"), label("omarchy-a"));
    // Orchard's list: by id, by an id it had before, in any case.
    let mut listed = Flow::new();
    listed.systems = systems(Orchard::Dev);
    listed.systems[1].formerly = vec!["alpine-minimal".into()];
    assert_eq!(shown(&listed, "omarchy-a"), named("Omarchy A"));
    assert_eq!(shown(&listed, "OMARCHY-A"), named("Omarchy A"));
    assert_eq!(shown(&listed, "minimal-linux"), named("Minimal Alpine"));
    assert_eq!(shown(&listed, "alpine-minimal"), named("Minimal Alpine"));
    // Never a guess: what looks like a name, or part of an id, stays.
    for other in ["Debian", "omarchy", "omarchy-a-2", "Omarchy A", "", "disk0s3"] {
        assert_eq!(shown(&listed, other), label(other), "{other:?}");
    }
    // No list read (the system was named): the chosen system's release says it.
    let mut released = Flow::new();
    released.system = Some(Chosen { id: "omarchy-a".into(), channel: Channel::Stable });
    assert_eq!(shown(&released, "omarchy-a"), label("omarchy-a"), "no release read yet");
    released.release = Some(ReleaseInfo { name: "Omarchy A".into(), ..Default::default() });
    assert_eq!(shown(&released, "omarchy-a"), named("Omarchy A"));
    assert_eq!(shown(&released, "minimal-linux"), label("minimal-linux"), "another system's label: not this release's name");
    // The boot partition of an install: a helper, never a system.
    for boot in ["BOOT", "boot"] {
        assert_eq!(listed.shown(&part(boot, "FAT32")), PartitionShown { name: boot.into(), system: false, helper: true });
    }
    assert!(part("BOOT", "vfat").is_boot() && !part("bootstrap", "ext4").is_boot());
    // A layout's partitions, as a screen lists them.
    let layout = Layout { outside: vec![part("BOOT", "FAT32"), part("omarchy-a", "ext4"), part("Debian", "ext4")], ..layout() };
    let names: Vec<(String, bool)> = layout.outside.iter().map(|p| listed.shown(p)).map(|p| (p.name, p.helper)).collect();
    assert_eq!(names, [("BOOT".into(), true), ("Omarchy A".into(), false), ("Debian".into(), false)]);
}

/// Third round, 1. A pick that told no ECID where it was picked (a running
/// Linux of ours names its board only) comes back under its ECID: known
/// again by its board, taken, and the pick is that device from here on.
#[test]
fn a_pick_without_an_ecid_is_known_again_under_its_ecid() {
    let app = App::Installer;
    let linux = Device { id: DeviceId("board-j71b".into()), ..ipad6() };
    let other = Device { id: DeviceId("0xbbbb".into()), board: "j72b".into(), name: "iPad (6th generation) Cellular".into(), ..ipad6() };
    let unit = Device { id: DeviceId("0xaaaa".into()), ..ipad6() };
    let (flow, _) = run(app, started(), vec![seen(linux.clone(), UsbMode::Installed), seen(other.clone(), UsbMode::Normal), Event::ChooseDevice(linux.id.clone()), Event::Detached { id: linux.id.clone() }]);
    assert_eq!(flow.awaits_chosen().map(|d| d.id.clone()), Some(linux.id.clone()));
    // Another board's device is not it.
    let (flow, _) = step(app, flow, seen(other.clone(), UsbMode::Dfu));
    assert!(matches!(flow.state, State::Connect) && flow.chosen == Some(linux.id.clone()));
    // The same unit, restarted into DFU mode, where the boot ROM names it.
    let (back, _) = step(app, flow.clone(), seen(unit.clone(), UsbMode::Dfu));
    assert!(matches!(&back.state, State::Found { device, mode: UsbMode::Dfu, .. } if device.id == unit.id), "{:?}", back.state);
    assert_eq!((back.chosen.clone(), back.awaits_chosen()), (Some(unit.id.clone()), None), "the pick is the unit, for the runtime to narrow by");
    // Two of that kind could be meant (one beside the pick is told of as
    // the same device): nothing tells them apart, and the person chooses again.
    let mut two = flow.clone();
    two.beside = vec![Other { name: unit.name.clone(), mode: "ios".into(), held_by: None }];
    let (two, _) = step(app, two, seen(unit.clone(), UsbMode::Dfu));
    assert!(matches!(two.state, State::Connect) && two.awaits_chosen().is_some(), "{:?}", two.state);
    let (two, _) = run(app, two, vec![Event::ChooseAgain, seen(unit.clone(), UsbMode::Dfu)]);
    assert!(two.chosen.is_none() && matches!(&two.state, State::Found { device, .. } if device.id == unit.id));
    // A pick that told its ECID is only ever itself, whatever its board.
    let (named, _) = run(app, started(), vec![seen(unit.clone(), UsbMode::Normal), seen(other, UsbMode::Normal), Event::ChooseDevice(unit.id.clone()), Event::Detached { id: unit.id.clone() }, seen(Device { id: DeviceId("0xcccc".into()), ..ipad6() }, UsbMode::Dfu)]);
    assert!(matches!(named.state, State::Connect) && named.chosen == Some(unit.id));
}

/// Third round, 1 (the reviewer's other test, which held): the picked
/// device is waited for and taken when it is back, and never the other.
#[test]
fn the_picked_device_is_waited_for_and_taken_when_it_is_back() {
    let app = App::Installer;
    let (a, b) = (Device { id: DeviceId("aaaa".into()), ..ipad6() }, Device { id: DeviceId("bbbb".into()), ..ipad6() });
    let (flow, _) = run(app, started(), vec![seen(a.clone(), UsbMode::Recovery), seen(b.clone(), UsbMode::Normal), Event::ChooseDevice(a.id.clone()), Event::Detached { id: a.id.clone() }]);
    assert_eq!(flow.awaits_chosen().map(|d| d.id.clone()), Some(a.id.clone()));
    let (flow, _) = step(app, flow, seen(b.clone(), UsbMode::Normal));
    assert!(matches!(flow.state, State::Connect));
    let (back, _) = step(app, flow.clone(), seen(a.clone(), UsbMode::Normal));
    assert!(matches!(&back.state, State::Found { device, .. } if device.id == a.id));
    let (again, _) = run(app, flow, vec![Event::ChooseAgain, seen(b.clone(), UsbMode::Normal)]);
    assert!(again.chosen.is_none() && matches!(&again.state, State::Found { device, .. } if device.id == b.id));
}
