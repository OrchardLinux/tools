//! The split-recovery state model (installer-app.pen note `g72vG`): every
//! transition, through the whole flow (`step`).
use crate::*;

const GB: u64 = 1_000_000_000;

fn ipad(version: &str) -> Device {
    let v = |t: &str| Version::parse(t).unwrap();
    Device {
        id: DeviceId("0x1A2B".into()),
        board: "j71b".into(),
        name: "iPad (6th generation)".into(),
        model: Model::IpadHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Exact(v(version)),
        arm: false,
        routes: Routes {
            access: vec![
                Access { helper: Helper::Palera1n, versions: vec![(v("15.0"), None)] },
                Access { helper: Helper::Amethyst, versions: vec![(v("12.0"), Some(v("13.7")))] },
                Access { helper: Helper::Checkra1n, versions: vec![(v("12.0"), Some(v("14.8.1")))] },
                Access { helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1")))] },
            ],
            boot: vec![Start::Palera1n, Start::Checkra1n, Start::Ibss],
            kdfu: false,
        },
    }
}

/// An A12 iPad: the helper app is its only route.
fn a12() -> Device {
    let v = |t: &str| Version::parse(t).unwrap();
    Device {
        id: DeviceId("0x9C9C".into()),
        board: "j171".into(),
        routes: Routes { access: vec![Access { helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1")))] }], boot: vec![Start::Ibss], kdfu: false },
        ..ipad("16.5")
    }
}

fn record(restarts: u32, route: CopyRoute) -> SplitRecord {
    SplitRecord {
        running: true,
        interrupted: false,
        approved_apfs_bytes: 96 * GB,
        splittable_bytes: 128 * GB,
        apfs_bytes: 120 * GB,
        step: Some((34, 196, 120 * GB, 119_900_000_000)),
        restarts,
        route: Some(route),
    }
}

fn layout() -> Layout {
    Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 41, ipados_floor_gb: 0, snapshot: None, outside: vec![], outside_bytes: 0 }
}

/// A run of the installer with split checks, its device found running iPadOS.
fn found(device: Device) -> Flow {
    let mut flow = Flow { split_checks: true, ..Flow::new() };
    flow = feed(flow, &mut Vec::new(), Event::Attached { device, mode: UsbMode::Normal });
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }));
    flow
}

fn feed(flow: Flow, effects: &mut Vec<Effect>, event: Event) -> Flow {
    let (flow, more) = step(App::Installer, flow, event);
    effects.extend(more.into_iter().filter(|e| !matches!(e, Effect::Fetch(_))));
    flow
}

fn feed_all(mut flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut effects = Vec::new();
    for event in events {
        flow = feed(flow, &mut effects, event);
    }
    (flow, effects)
}

#[test]
fn s0_continue_on_found_waits_for_the_ipads_answer() {
    let (flow, effects) = feed_all(found(ipad("16.5")), vec![Event::Continue]);
    assert!(matches!(flow.state, State::Found { .. }), "held: {:?}", flow.state);
    assert!(flow.continue_waiting && effects.is_empty());
    // Locked since it started: still held, until the copy can be read.
    let (flow, effects) = feed_all(flow, vec![Event::SplitChecked(SplitCheck::Locked)]);
    assert!(matches!(flow.state, State::Found { .. }) && effects.is_empty());
    let (flow, effects) = feed_all(flow, vec![Event::Continue, Event::SplitChecked(SplitCheck::Clear { helper: false })]);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Prepare, awaits_start: true, .. }), "{:?}", flow.state);
    assert!(!effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "Start on the round's screen restarts it: {effects:?}");
    // Once read, Continue goes on at once; an unreadable copy decides nothing.
    let (flow, _) = feed_all(found(ipad("16.5")), vec![Event::SplitChecked(SplitCheck::Unknown { helper: false }), Event::Continue]);
    assert!(matches!(flow.state, State::DfuAgain { .. }));
}

#[test]
fn s1_through_dfu_mode_continues_at_the_approved_size_without_asking() {
    let device = ipad("16.5");
    let (flow, effects) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::Palera1n)))]);
    assert!(matches!(flow.state, State::SplitInterrupted { .. }));
    assert!(effects.is_empty(), "nothing restarts before Continue: {effects:?}");
    assert_eq!(flow.options.helper, Some(Helper::Palera1n));
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::SplitInterrupted);
    // 8.16 Continue: the round's screen; its Start sends it into recovery
    // mode, then DFU mode, then the helper.
    let (flow, effects) = feed_all(flow, vec![Event::Continue]);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::CheckSplit, awaits_start: true, .. }));
    assert!(effects.is_empty(), "{effects:?}");
    let (flow, effects) = feed_all(flow, vec![Event::Continue]);
    assert_eq!(effects, vec![Effect::EnterRecovery(device.id.clone())]);
    let (flow, effects) = feed_all(flow, vec![Event::Detached { id: device.id.clone() }, Event::Attached { device: device.clone(), mode: UsbMode::Dfu }]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }));
    assert!(effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))) || flow.boot_waiting.is_some());
    // S3: the helper answers; the split continues (8.18), no slider, no approval.
    let (flow, effects) = feed_all(flow, vec![Event::Attached { device: device.clone(), mode: UsbMode::Normal }, Event::IpadosReady { layout: layout() }]);
    assert!(matches!(flow.state, State::Splitting { omarchy_gb: 32, link: Link::Up, reopened: false, .. }), "{:?}", flow.state);
    assert!(flow.continuing == Some(96) && flow.resume.is_none());
    assert_eq!(effects, vec![Effect::ContinueSplit { apfs_bytes: 96 * GB, splittable_bytes: 128 * GB }]);
    // S4: done as any split.
    let (flow, _) = feed_all(flow, vec![Event::SplitFinished { ok: true }]);
    assert!(matches!(flow.state, State::SplitDone { omarchy_gb: 32, .. }) && flow.continuing.is_none());
}

#[test]
fn s1_with_the_helper_app_waits_for_it_and_puts_it_there_again() {
    let device = ipad("16.5");
    let (flow, effects) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::App)))]);
    assert!(matches!(flow.state, State::SplitInterrupted { .. }));
    assert_eq!(flow.options.helper, Some(Helper::Dopamine));
    assert_eq!(effects, vec![Effect::InstallHelper(device.id.clone())]);
    // Still signed: it waits on 8.17 for the user to open the app.
    let (flow, _) = feed_all(flow, vec![Event::HelperInstalled, Event::Continue]);
    assert!(matches!(flow.state, State::SplitInterrupted { .. }));
    let (flow, effects) = feed_all(flow, vec![Event::IpadosReady { layout: layout() }]);
    assert!(matches!(flow.state, State::Splitting { omarchy_gb: 32, .. }) && flow.continuing.is_some());
    assert_eq!(effects, vec![Effect::ContinueSplit { apfs_bytes: 96 * GB, splittable_bytes: 128 * GB }]);
    // Its signature ran out: Apple's sign-in, then the app again (7.x), then on.
    let (flow, _) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::App))), Event::HelperNeedsSignIn]);
    assert!(matches!(flow.state, State::HelperSignIn { .. }) && flow.resume.is_some());
    let (flow, _) = feed_all(flow, vec![Event::SignedIn, Event::HelperInstalled, Event::IpadosReady { layout: layout() }]);
    assert!(matches!(flow.state, State::Splitting { .. }) && flow.continuing.is_some());
}

#[test]
fn s1_options_change_the_route_for_this_round() {
    let device = ipad("16.5");
    let (flow, _) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::Palera1n)))]);
    let options = Options { helper: Some(Helper::Dopamine), ..flow.options.clone() };
    let (flow, effects) = feed_all(flow, vec![Event::SetOptions(options)]);
    assert!(matches!(flow.state, State::SplitInterrupted { .. }));
    assert_eq!(effects, vec![Effect::InstallHelper(device.id.clone())]);
    // 8.17 has no Continue: nothing goes into recovery mode.
    let (flow, effects) = feed_all(flow, vec![Event::Continue]);
    assert!(matches!(flow.state, State::SplitInterrupted { .. }) && effects.is_empty());
}

#[test]
fn a12_route_never_boots_palera1n_for_the_split() {
    let device = a12();
    let (flow, effects) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::App)))]);
    assert_eq!(effects, vec![Effect::InstallHelper(device.id.clone())]);
    // Put into DFU mode by hand from there: restarted normally instead, and back on 8.17.
    let (flow, effects) = feed_all(flow, vec![Event::Detached { id: device.id.clone() }, Event::Attached { device: device.clone(), mode: UsbMode::Dfu }]);
    assert!(matches!(flow.state, State::Found { restart: true, .. }), "{:?}", flow.state);
    assert!(!effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))));
}

#[test]
fn s2_stops_after_the_second_restart_at_the_same_step() {
    let device = ipad("16.5");
    // Found after the second restart.
    let tight = SplitRecord { apfs_bytes: 120 * GB, ..record(1, CopyRoute::Palera1n) };
    let (flow, effects) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(tight))]);
    assert!(matches!(flow.state, State::SplitStopped { .. }) && effects.is_empty());
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::SplitStopped);
    // 8.19: nothing to continue.
    let (flow, effects) = feed_all(flow, vec![Event::Continue]);
    assert!(matches!(flow.state, State::SplitStopped { .. }) && effects.is_empty());
    // The same during a continued split this run watched.
    let mut flow = found(device.clone());
    flow.state = State::Splitting { device: device.clone(), omarchy_gb: 32, link: Link::Up, reopened: false, progress: None };
    let (flow, effects) = feed_all(
        flow,
        vec![
            Event::Detached { id: device.id.clone() },
            Event::Attached { device: device.clone(), mode: UsbMode::Normal },
            Event::SplitChecked(SplitCheck::Interrupted(record(1, CopyRoute::Palera1n))),
        ],
    );
    assert!(matches!(flow.state, State::SplitStopped { .. }), "{:?}", flow.state);
    assert!(!effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_))));
}

#[test]
fn s2_with_room_installs_in_the_space_already_free() {
    let device = ipad("16.5");
    let freed = SplitRecord { apfs_bytes: 52 * GB, splittable_bytes: 64 * GB, approved_apfs_bytes: 32 * GB, ..record(1, CopyRoute::Palera1n) };
    let (flow, _) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(freed))]);
    let State::SplitStopped { record, .. } = &flow.state else { panic!("{:?}", flow.state) };
    assert_eq!(record.free_gb(), 12);
    let (flow, effects) = feed_all(flow, vec![Event::Continue]);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::CheckSplit, awaits_start: true, .. }));
    assert!(effects.is_empty(), "{effects:?}");
    let (flow, effects) = feed_all(flow, vec![Event::Continue]);
    assert_eq!(effects, vec![Effect::EnterRecovery(device.id.clone())]);
    let (flow, effects) = feed_all(
        flow,
        vec![Event::Attached { device: device.clone(), mode: UsbMode::Dfu }, Event::Attached { device: device.clone(), mode: UsbMode::Normal }, Event::IpadosReady { layout: layout() }],
    );
    assert!(matches!(flow.state, State::Splitting { omarchy_gb: 12, .. }), "{:?}", flow.state);
    assert!(effects.contains(&Effect::ContinueSplit { apfs_bytes: 52 * GB, splittable_bytes: 64 * GB }));
}

#[test]
fn s3_refused_goes_to_the_split_screen_with_the_reason() {
    let device = ipad("16.5");
    let (flow, _) = feed_all(found(device.clone()), vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::App))), Event::IpadosReady { layout: layout() }]);
    assert!(matches!(flow.state, State::Splitting { .. }));
    let (flow, _) = feed_all(flow, vec![Event::SplitRefused("The storage changed.".into()), Event::IpadosReady { layout: layout() }]);
    assert!(matches!(flow.state, State::ChooseSplit { approved: false, .. }), "{:?}", flow.state);
    assert_eq!(flow.split_problem.as_deref(), Some("The storage changed."));
    assert!(flow.resume.is_none() && flow.continuing.is_none());
}

#[test]
fn s3_restart_again_at_another_step_interrupts_again() {
    let device = ipad("16.5");
    let mut flow = found(device.clone());
    flow.state = State::Splitting { device: device.clone(), omarchy_gb: 32, link: Link::Up, reopened: false, progress: None };
    let (flow, _) = feed_all(
        flow,
        vec![Event::Detached { id: device.id.clone() }, Event::Attached { device: device.clone(), mode: UsbMode::Normal }, Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::Palera1n)))],
    );
    assert!(matches!(flow.state, State::SplitInterrupted { .. }));
}

#[test]
fn a_split_found_running_is_watched_never_restarted() {
    let device = ipad("14.8");
    let (flow, effects) = feed_all(found(device.clone()), vec![Event::Continue, Event::SplitChecked(SplitCheck::Running(record(0, CopyRoute::Checkra1n)))]);
    assert!(matches!(flow.state, State::Splitting { reopened: true, omarchy_gb: 32, .. }), "{:?}", flow.state);
    assert!(effects.is_empty(), "{effects:?}");
}

#[test]
fn a_frozen_ipad_is_left_alone() {
    let device = ipad("16.5");
    let mut flow = found(device.clone());
    flow.state = State::Splitting { device: device.clone(), omarchy_gb: 32, link: Link::Up, reopened: false, progress: None };
    let (flow, effects) = feed_all(flow, vec![Event::CompanionLost, Event::SplitChecked(SplitCheck::Unknown { helper: true })]);
    assert!(matches!(flow.state, State::Splitting { .. }) && effects.is_empty());
}

#[test]
fn the_split_screen_back_in_ipados_without_its_helper_starts_from_found() {
    let device = ipad("16.5");
    let mut flow = found(device.clone());
    flow.state = State::ChooseSplit { device: device.clone(), layout: layout(), omarchy_gb: 32, approved: false };
    // A cable glitch: the helper is still there.
    let (flow, _) = feed_all(flow, vec![Event::SplitChecked(SplitCheck::Clear { helper: true })]);
    assert!(matches!(flow.state, State::ChooseSplit { .. }));
    // "Restart your iPad, then try again": back without the helper.
    let (flow, _) = feed_all(flow, vec![Event::SplitChecked(SplitCheck::Clear { helper: false })]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }));
}

#[test]
fn on_the_way_to_the_helper_the_split_to_continue_is_noted() {
    let device = ipad("16.5");
    let mut flow = found(device.clone());
    flow.state = State::WaitingForIpados { device: device.clone(), slow: false };
    let (flow, _) = feed_all(flow, vec![Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::Palera1n)))]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }) && flow.resume.is_some());
    let (flow, effects) = feed_all(flow, vec![Event::IpadosReady { layout: layout() }]);
    assert!(matches!(flow.state, State::Splitting { .. }));
    assert!(effects.contains(&Effect::ContinueSplit { apfs_bytes: 96 * GB, splittable_bytes: 128 * GB }));
    // Start over drops it; the iPad's copy brings it back on the next sighting.
    let mut flow = found(device.clone());
    flow.resume = Some(Resume { record: record(0, CopyRoute::Palera1n), in_free_space: false });
    flow.state = State::WaitingForIpados { device, slow: true };
    let (flow, _) = feed_all(flow, vec![Event::Retry]);
    assert!(flow.resume.is_none());
}

#[test]
fn the_launcher_ignores_the_split_check() {
    let mut flow = Flow { split_checks: true, ..Flow::new() };
    flow.state = State::Found { device: ipad("16.5"), mode: UsbMode::Normal, confirm_skip: false, restart: false };
    let (flow, effects) = step(App::Launcher, flow, Event::SplitChecked(SplitCheck::Interrupted(record(0, CopyRoute::Palera1n))));
    assert!(matches!(flow.state, State::Found { .. }));
    assert!(!effects.iter().any(|e| matches!(e, Effect::InstallHelper(_))));
}

#[test]
fn s3_from_the_split_screen_when_the_helper_answered_first() {
    let device = ipad("16.5");
    let mut flow = found(device.clone());
    flow = feed(flow, &mut Vec::new(), Event::IpadosReady { layout: layout() });
    assert!(matches!(flow.state, State::ChooseSplit { .. }));
    // The helper counted the restart when it started: the copy says interrupted.
    let counted = SplitRecord { running: false, interrupted: true, ..record(0, CopyRoute::Palera1n) };
    let counted = SplitRecord { restarts: 1, ..counted };
    let (flow, effects) = feed_all(flow, vec![Event::SplitChecked(SplitCheck::Interrupted(counted))]);
    assert!(matches!(flow.state, State::Splitting { omarchy_gb: 32, .. }) && flow.continuing.is_some(), "{:?}", flow.state);
    assert_eq!(effects, vec![Effect::ContinueSplit { apfs_bytes: 96 * GB, splittable_bytes: 128 * GB }]);
}
