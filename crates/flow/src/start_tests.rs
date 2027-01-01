//! A start that failed: nothing starts again by itself, and a device that
//! is back in its own iOS while the ramdisk is started has failed at once.
use crate::*;

/// The iPad Air (A7), as orchard's routes.toml has it.
fn air() -> Device {
    let v = |a, b, c| Version(a, b, c);
    Device {
        id: DeviceId("0xA1".into()),
        board: "j71".into(),
        name: "iPad Air (Wi-Fi)".into(),
        model: Model::IpadHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Exact(v(12, 5, 5)),
        routes: Routes {
            access: vec![
                Access { named: false, helper: Helper::Amethyst, versions: vec![(v(12, 0, 0), Some(v(13, 7, 0)))] },
                Access { named: false, helper: Helper::Checkra1n, versions: vec![(v(12, 0, 0), Some(v(14, 8, 1)))] },
                Access { named: true, helper: Helper::Ramdisk, versions: vec![(v(12, 0, 0), None)] },
            ],
            boot: vec![Start::Ibss, Start::Checkra1n],
            kdfu: false,
            from_dfu: false,
        },
        arm: false,
        a11: false,
        passcode: None,
        whole_device: false,
    }
}

fn terminal() -> Options {
    Options { wait_for_start: true, restart_linux: true, recommend_named: true, settles_storage: true, picks_device: true, ..Options::default() }
}

/// The flow in `state`, the device last seen in DFU mode.
fn starting(state: State, options: Options) -> Flow {
    Flow { state, options, at: Some((air().id, UsbMode::Dfu)), ramdisk_through_pongo: Some(Vec::new()), ..Flow::new() }
}

fn steps(app: App, mut flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut effects = Vec::new();
    for event in events {
        let (next, mut more) = step(app, flow, event);
        flow = next;
        effects.append(&mut more);
    }
    (flow, effects)
}

fn starts(effects: &[Effect]) -> usize {
    effects.iter().filter(|e| matches!(e, Effect::BootIpadosWithOverlay(_) | Effect::BootInstallEnv(_) | Effect::ListEntries(_))).count()
}

const GASTER: &str = "the boot ROM did not run gaster's patch after the USB reset";

/// 2026-12-31, an iPad Air: gaster gave up at 82.5 s (the exploit can't
/// start over in that DFU session), the iPad had gone off USB at 82.1 s
/// and was back in DFU mode at 82.8 s, and the ramdisk was started a
/// second time by itself. The failure stays, and only Start goes on. In
/// either order of the two USB events around the failure, and for every
/// start: the helper's, the install system's and the launcher's.
#[test]
fn a_failed_start_is_never_started_again_by_the_device_coming_back_in_dfu_mode() {
    let off = || Event::Detached { id: air().id };
    let back = || Event::Attached { device: air(), mode: UsbMode::Dfu };
    let failed = || Event::ChainFailed(GASTER.into());
    let cases: Vec<(&str, App, State, Again)> = vec![
        ("the ramdisk", App::Installer, State::WaitingForIpados { device: air(), slow: false }, Again::RetryPrepare),
        ("the install system", App::Installer, State::CreateAccount { device: air(), account: Account::default(), env: None, erase_approved: false, slow: false }, Again::Retry),
        ("an installed system", App::Launcher, State::Launching { device: air() }, Again::Retry),
    ];
    for (name, app, state, why) in cases {
        for order in [vec![off(), failed(), back()], vec![failed(), off(), back()], vec![off(), back(), failed()], vec![failed(), back()]] {
            let (flow, e) = steps(app, starting(state.clone(), terminal()), order.clone());
            assert_eq!(starts(&e), 0, "{name}, {order:?}: {e:?}");
            assert!(matches!(&flow.state, State::DfuAgain { why: again, seen: Some(UsbMode::Dfu), recovery: None, .. } if *again == why), "{name}: {:?}", flow.state);
            assert_eq!(flow.start_problem.as_deref(), Some(GASTER), "{name}");
            assert!(!flow.start_under_way(), "{name}");
            // Enumerating anew once more changes nothing.
            let (flow, e) = steps(app, flow, vec![off(), back()]);
            assert_eq!(starts(&e), 0, "{name}: {e:?}");
            // Start (Try again): one start, from where it is.
            assert!(flow.tries_again(app), "{name}");
            let (flow, e) = steps(app, flow, vec![Event::Continue]);
            assert_eq!(starts(&e), 1, "{name}: {e:?}");
            assert!(flow.start_under_way() && flow.dfu_spent.is_none(), "{name}");
        }
    }
    // The window's round is the same: its Start is the person's too.
    let (flow, e) = steps(App::Installer, starting(State::WaitingForIpados { device: air(), slow: false }, Options::default()), vec![off(), failed(), back()]);
    assert_eq!(starts(&e), 0, "{e:?}");
    assert!(matches!(flow.state, State::DfuAgain { .. }));
}

/// DFU mode entered anew is still taken by itself: the device was seen
/// in another mode since the failure (its iOS, recovery mode), or the
/// person acted on the round (the buttons' steps).
#[test]
fn dfu_mode_entered_anew_after_a_failed_start_is_taken() {
    let helper = || starting(State::WaitingForIpados { device: air(), slow: false }, terminal());
    let off = || Event::Detached { id: air().id };
    let seen = |mode| Event::Attached { device: air(), mode };
    // Through its iOS.
    let (flow, e) = steps(App::Installer, helper(), vec![off(), Event::ChainFailed(GASTER.into()), seen(UsbMode::Normal)]);
    assert!(flow.dfu_spent.is_none() && starts(&e) == 0);
    let (_, e) = steps(App::Installer, flow, vec![off(), seen(UsbMode::Dfu)]);
    assert_eq!(starts(&e), 1, "{e:?}");
    // Through recovery mode.
    let (flow, _) = steps(App::Installer, helper(), vec![off(), Event::ChainFailed(GASTER.into()), seen(UsbMode::Recovery)]);
    let (_, e) = steps(App::Installer, flow, vec![off(), seen(UsbMode::Dfu)]);
    assert_eq!(starts(&e), 1, "{e:?}");
    // The buttons' steps chosen for the try ("Buttons only"), from DFU mode.
    let buttons = Options { skip_recovery: true, ..terminal() };
    let (flow, _) = steps(App::Installer, helper(), vec![off(), Event::ChainFailed(GASTER.into()), Event::SetOptions(buttons)]);
    assert!(flow.dfu_spent.is_none());
    let (_, e) = steps(App::Installer, flow, vec![seen(UsbMode::Dfu)]);
    assert_eq!(starts(&e), 1, "{e:?}");
}

/// The same run, 6 s later: the second gaster lost the iPad, its iPadOS
/// was back at 105 s, and the run showed "Reading the storage" until
/// gaster's limit at 204 s. A device that runs its own iOS while the
/// ramdisk is started on it has failed at once; Try again then goes
/// through recovery mode, with one start at its end.
#[test]
fn ios_back_while_the_ramdisk_starts_is_a_failed_start_at_once() {
    let id = air().id;
    let helper = starting(State::WaitingForIpados { device: air(), slow: false }, terminal());
    assert_eq!(helper.helper(), Some(Helper::Ramdisk));
    let (flow, e) = steps(App::Installer, helper.clone(), vec![Event::Detached { id: id.clone() }, Event::Attached { device: air(), mode: UsbMode::Normal }]);
    // (Listed like iOS, the ramdisk itself is no failure.)
    assert!(matches!(flow.state, State::WaitingForIpados { .. }) && starts(&e) == 0, "{:?}", flow.state);
    let (flow, e) = steps(App::Installer, flow, vec![Event::RunsIos(id.clone())]);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::RetryPrepare, seen: Some(UsbMode::Normal), awaits_start: true, .. }), "{:?}", flow.state);
    assert!(e.is_empty() && !flow.start_under_way() && flow.left_start(&helper), "{e:?}");
    assert_eq!(flow.start_problem.as_deref(), Some("it restarted normally instead"));
    assert!(flow.dfu_spent.is_none());
    // The tool's own late word (its time limit) starts nothing and changes nothing.
    let before = flow.state.clone();
    let (flow, e) = steps(App::Installer, flow, vec![Event::ChainFailed("gaster: tool time limit is up".into())]);
    assert!(e.is_empty() && flow.state == before, "{e:?}");
    // Try again: into recovery mode, and nothing else.
    let (flow, e) = steps(App::Installer, flow, vec![Event::Continue]);
    assert_eq!(e, vec![Effect::EnterRecovery(id.clone())]);
    // The round to its end: one start of the ramdisk.
    let (flow, e) = steps(App::Installer, flow, vec![Event::Detached { id: id.clone() }, Event::Attached { device: air(), mode: UsbMode::Recovery }, Event::Detached { id: id.clone() }, Event::Attached { device: air(), mode: UsbMode::Dfu }]);
    assert_eq!(e.iter().filter(|e| matches!(e, Effect::BootIpadosWithOverlay(_))).count(), 1, "{e:?}");
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    // Where iOS is what the helper's start brings up (checkra1n's,
    // palera1n's), it is no failure; nor is another device's.
    let ios = Options { helper: Some(Helper::Checkra1n), ..terminal() };
    let other = starting(State::WaitingForIpados { device: air(), slow: false }, ios);
    assert_eq!(other.helper(), Some(Helper::Checkra1n));
    let (flow, _) = steps(App::Installer, other, vec![Event::Attached { device: air(), mode: UsbMode::Normal }, Event::RunsIos(id)]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    let (flow, _) = steps(App::Installer, helper, vec![Event::RunsIos(DeviceId("0xB2".into()))]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }));
}

/// 2026-12-31: the buttons were missed, iPadOS started again, and the run
/// went straight into the same way once more. A try that ends back in the
/// device's own system leaves the way to the person again, whichever way
/// it was, for every round (the split's, the install's, the launcher's);
/// and either choice takes effect.
#[test]
fn a_missed_try_leaves_the_way_into_dfu_mode_to_the_person_again() {
    let id = air().id;
    let ios = || Event::Attached { device: air(), mode: UsbMode::Normal };
    let round = |why, seen, by_hand| State::DfuAgain { device: air(), why, seen, recovery: None, again: false, awaits_start: false, by_hand, started: false };
    let with = |state: State, options: Options| Flow { state, options, ..Flow::new() };
    for (app, why) in [(App::Installer, Again::Prepare), (App::Installer, Again::Install), (App::Installer, Again::Retry), (App::Launcher, Again::Install)] {
        // The buttons alone, missed.
        let hand = Options { skip_recovery: true, ..terminal() };
        let (flow, e) = steps(app, with(round(why, None, true), hand), vec![ios()]);
        assert!(e.is_empty(), "{why:?}: {e:?}");
        assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Normal), again: true, awaits_start: true, by_hand: false, .. }), "{why:?}: {:?}", flow.state);
        assert!(flow.last_by_hand && !flow.options.skip_recovery, "{why:?}");
        // Through recovery this time: it is restarted into it.
        let (guided, e) = steps(app, flow.clone(), vec![Event::Continue]);
        assert!(e.contains(&Effect::EnterRecovery(id.clone())), "{why:?}: {e:?}");
        assert!(matches!(guided.state, State::DfuAgain { by_hand: false, .. }) && !guided.last_by_hand, "{why:?}");
        // The buttons again: their steps, and nothing is restarted.
        let buttons = Options { skip_recovery: true, ..flow.options.clone() };
        let (again, e) = steps(app, flow, vec![Event::SetOptions(buttons), Event::Continue]);
        assert!(matches!(again.state, State::DfuAgain { by_hand: true, .. }) && again.last_by_hand && !e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{why:?}: {e:?}");
        // The guided run, missed: the same question, recovery lit.
        let (flow, _) = steps(app, with(round(why, Some(UsbMode::Recovery), false), terminal()), vec![ios()]);
        assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Normal), again: true, awaits_start: true, by_hand: false, .. }), "{why:?}: {:?}", flow.state);
        assert!(!flow.last_by_hand, "{why:?}");
        // And the buttons after it take effect too.
        let buttons = Options { skip_recovery: true, ..flow.options.clone() };
        let (again, e) = steps(app, flow, vec![Event::SetOptions(buttons), Event::Continue]);
        assert!(matches!(again.state, State::DfuAgain { by_hand: true, .. }) && !e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{why:?}: {e:?}");
    }
    // The window's round is as it was: its buttons' steps again.
    let hand = Options { skip_recovery: true, ..Options::default() };
    let (flow, _) = steps(App::Installer, with(round(Again::Install, None, true), hand), vec![ios()]);
    assert!(matches!(flow.state, State::DfuAgain { by_hand: true, awaits_start: false, .. }) && !flow.last_by_hand, "{:?}", flow.state);
}

/// The way taken last holds for what is asked next, and either answer
/// takes effect there too: the buttons' round got into DFU mode, the start
/// failed, and the device is back in its own system. "Buttons only" is
/// where the question stands; through recovery restarts it into recovery
/// mode (the option cleared), the buttons again count their steps. The
/// same for the round after a split.
#[test]
fn the_way_taken_last_holds_for_the_next_round_and_either_answer_takes_effect() {
    let id = air().id;
    let seen = |mode| Event::Attached { device: air(), mode };
    let off = || Event::Detached { id: air().id };
    let buttons = Options { skip_recovery: true, ..terminal() };
    for (app, why, failed) in [(App::Installer, Again::Prepare, Again::RetryPrepare), (App::Installer, Again::Install, Again::Retry), (App::Launcher, Again::Install, Again::Retry)] {
        // Asked in its own system; the buttons, and DFU mode: it starts.
        let asked = Flow { state: State::DfuAgain { device: air(), why, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false }, options: terminal(), at: Some((id.clone(), UsbMode::Normal)), ramdisk_through_pongo: Some(Vec::new()), ..Flow::new() };
        assert!(!asked.last_by_hand);
        let (flow, e) = steps(app, asked, vec![Event::SetOptions(buttons.clone()), Event::Continue, off(), seen(UsbMode::Dfu)]);
        assert!(flow.last_by_hand && flow.start_under_way() && starts(&e) == 1, "{why:?}: {:?} {e:?}", flow.state);
        // The start fails, the device back in its own system: the round
        // again, waiting, with nothing sent to the device.
        let (flow, e) = steps(app, flow, vec![off(), seen(UsbMode::Normal), Event::RunsIos(id.clone()), Event::ChainFailed("it restarted normally instead".into())]);
        assert!(matches!(&flow.state, State::DfuAgain { why: again, seen: Some(UsbMode::Normal), awaits_start: true, by_hand: false, recovery: None, .. } if *again == failed), "{why:?}: {:?}", flow.state);
        assert!(e.is_empty() && flow.last_by_hand && flow.start_problem.is_some(), "{why:?}: {e:?}");
        // Nothing comes of waiting, nor of the tool's late word.
        let (flow, e) = steps(app, flow, vec![Event::Timeout, Event::ChainFailed("the tool's time limit is up".into())]);
        assert!(e.is_empty() && matches!(flow.state, State::DfuAgain { awaits_start: true, .. }), "{why:?}: {e:?}");
        // Through recovery this time.
        let guided = Options { skip_recovery: false, ..flow.options.clone() };
        let (through, e) = steps(app, flow.clone(), vec![Event::SetOptions(guided), Event::Continue]);
        assert!(e.contains(&Effect::EnterRecovery(id.clone())) && !through.last_by_hand && !through.options.skip_recovery, "{why:?}: {e:?}");
        // Or the buttons once more.
        let (hand, e) = steps(app, flow, vec![Event::SetOptions(buttons.clone()), Event::Continue]);
        assert!(matches!(hand.state, State::DfuAgain { by_hand: true, .. }) && hand.last_by_hand && !e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{why:?}: {e:?}");
        // One start at its end, and one only.
        let (flow, e) = steps(app, hand, vec![off(), seen(UsbMode::Dfu)]);
        assert!(flow.start_under_way() && starts(&e) == 1, "{why:?}: {:?} {e:?}", flow.state);
    }
}
