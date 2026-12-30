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

/// 13. The device picked among several is the run's until it leaves
/// before anything was begun with it: then the run is for whichever comes
/// next, and the others are no longer "beside" it.
#[test]
fn a_picked_device_that_leaves_on_found_is_no_longer_the_runs() {
    let app = App::Installer;
    let other = Device { id: DeviceId("0x9999".into()), ..ipad6() };
    let several = vec![Seen { device: ipad6(), mode: UsbMode::Normal }, Seen { device: other.clone(), mode: UsbMode::Normal }];
    let mut flow = Flow { options: installs(), state: State::Several { devices: several }, ..Flow::new() };
    flow.others = vec![Other { name: "iPad".into(), mode: "ios".into(), held_by: None }];
    let (flow, _) = step(app, flow, Event::ChooseDevice(ipad6().id));
    assert_eq!(flow.chosen, Some(ipad6().id));
    assert!(matches!(flow.state, State::Found { .. }) && !flow.beside.is_empty());
    // Still the run's while it is worked on, off USB or not.
    let round = Flow { state: State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: true }, ..flow.clone() };
    let (round, _) = step(app, round, Event::Detached { id: ipad6().id });
    assert_eq!(round.chosen, Some(ipad6().id));
    // Unplugged on Found: back to Connect, and nobody's.
    let (flow, _) = step(app, flow, Event::Detached { id: ipad6().id });
    assert!(matches!(flow.state, State::Connect), "{:?}", flow.state);
    assert_eq!(flow.chosen, None);
    assert!(flow.beside.is_empty());
    // The other one is found as any device is.
    let (flow, _) = step(app, flow, seen(other.clone(), UsbMode::Normal));
    assert!(matches!(&flow.state, State::Found { device, .. } if device.id == other.id), "{:?}", flow.state);
}
