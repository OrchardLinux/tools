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
