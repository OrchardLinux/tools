//! One test per screen and per edge case of the design (installer-app.pen).
use crate::*;

fn ipad6() -> Device {
    Device {
        id: DeviceId("0x1A2B".into()),
        board: "j71b".into(),
        name: "iPad (6th generation)".into(),
        model: Model::IpadHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Unknown,
        routes: a10(),
        arm: false,
        a11: false,
        passcode: None,
        whole_device: false,
    }
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// The routes of an A8 to A11 chip, as orchard's routes.toml has them.
fn a10() -> Routes {
    Routes {
        access: vec![
            Access { named: false, helper: Helper::Palera1n, versions: vec![(v("15.0"), None)] },
            Access { named: false, helper: Helper::Amethyst, versions: vec![(v("12.0"), Some(v("13.7")))] },
            Access { named: false, helper: Helper::Checkra1n, versions: vec![(v("12.0"), Some(v("14.8.1")))] },
            Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1"))), (v("26.0"), Some(v("26.0.1")))] },
        ],
        boot: vec![Start::Ibss, Start::Palera1n, Start::Checkra1n],
        kdfu: false,
        from_dfu: false,
    }
}

/// An iPhone XR: only Dopamine gets in, and only iBSS starts it, from
/// pwned DFU mode.
fn xr() -> Device {
    Device {
        id: DeviceId("0x7A8B".into()),
        board: "n841".into(),
        name: "iPhone XR".into(),
        model: Model::IphoneNoHome,
        sequence: Sequence::VolumeSequence,
        support: Support::Supported,
        arm: false,
        a11: false,
        passcode: None,
        whole_device: false,
        os: OsVersion::Unknown,
        routes: Routes {
            access: vec![Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1"))), (v("26.0"), Some(v("26.0.1")))] }],
            boot: vec![Start::Ibss],
            kdfu: false,
            from_dfu: false,
        },
    }
}

fn on(device: Device, version: &str) -> Device {
    Device { os: OsVersion::Exact(v(version)), ..device }
}

fn seen(device: Device, mode: UsbMode) -> Event {
    Event::Attached { device, mode }
}

fn ipad7() -> Device {
    Device { id: DeviceId("0x3C4D".into()), name: "iPad (7th generation)".into(), ..ipad6() }
}

fn ipad8() -> Device {
    Device { id: DeviceId("0x5E6F".into()), name: "iPad (8th generation)".into(), support: Support::Unsupported, ..ipad6() }
}

fn fresh() -> Layout {
    Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] }
}

/// The list of what an install erases is what its plan erases.
#[test]
fn an_install_erases_only_what_it_replaces() {
    let on = |replaces| Layout { goes: Some(Goes { bytes: 60_000_000_000, replaces, boot: Some(0) }), ..split_before() };
    let names = |layout: &Layout| layout.erased().iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&on(Some(1))), ["omarchy-a"]);
    assert!(names(&on(None)).is_empty());
    // Taken in place, or not known: all of them.
    assert_eq!(names(&split_before()), ["BOOT", "omarchy-a"]);
}

fn split_before() -> Layout {
    Layout {
        total_gb: 128,
        ipados_gb: 64,
        ipados_used_gb: 41,
        ipados_floor_gb: 0,
        exact: None,
        snapshot: None,
        outside: vec![
            Partition { name: "BOOT".into(), filesystem: "FAT32".into(), gb: 1 },
            Partition { name: "omarchy-a".into(), filesystem: "ext4".into(), gb: 63 },
        ],
        goes: None, outside_bytes: 0,
        stays: vec![],
    }
}

fn account() -> Account {
    Account {
        username: "tablet".into(),
        password: "correct horse".into(),
        password_again: "correct horse".into(),
        pin: "123456".into(),
        pin_again: "123456".into(),
        ssh: false,
        pin_asked: true,
        none: false,
    }
}

#[test]
fn a_system_without_an_account_here_needs_none_typed() {
    assert!(!Account::default().valid());
    assert!(Account { none: true, ..Account::default() }.valid());
    assert!(Account { none: true, ssh: true, ..Account::default() }.valid());
}

#[test]
fn pin_counts_only_where_the_release_asks_for_one() {
    let no_pin = Account { pin: String::new(), pin_again: String::new(), ..account() };
    assert!(!no_pin.valid());
    assert!(Account { pin_asked: false, ..no_pin.clone() }.valid());
    assert!(!Account { pin_asked: false, password_again: "other".into(), ..no_pin }.valid());
}

/// Runs events through `update` and returns the final state and all effects.
fn run(app: App, state: State, events: Vec<Event>) -> (State, Vec<Effect>) {
    let mut effects = Vec::new();
    let mut state = state;
    for event in events {
        let (next, mut e) = update(app, state, event);
        state = next;
        effects.append(&mut e);
    }
    (state, effects)
}

fn dfu(device: Device) -> Event {
    Event::Attached { device, mode: UsbMode::Dfu }
}

fn kind(app: App, state: &State) -> ScreenKind {
    view(app, state).1
}

// ---- 1 Connect and Found ----

#[test]
fn connect_shows_the_cable_until_a_device_is_there() {
    let (d, k) = view(App::Installer, &State::start());
    assert_eq!(k, ScreenKind::Connect);
    assert!(!d.visible);
}

#[test]
fn welcome_is_up_until_get_started_and_misses_no_device() {
    let app = App::Installer;
    let (flow, _) = step(app, Flow::new(), Event::Welcome);
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Welcome);
    // A device plugged in meanwhile is found underneath.
    let (flow, _) = step(app, flow, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Welcome);
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(effects.iter().all(|e| matches!(e, Effect::Fetch(_))), "Get started starts nothing on the device: {effects:?}");
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Found);
    // The launcher has no Welcome.
    assert!(!step(App::Launcher, Flow::new(), Event::Welcome).0.welcome);
}

#[test]
fn a_device_is_found_in_whatever_mode_it_is_in() {
    for mode in [UsbMode::Normal, UsbMode::Recovery, UsbMode::Dfu, UsbMode::PwnedDfu, UsbMode::Pongo, UsbMode::Installed] {
        let (s, e) = update(App::Installer, State::start(), seen(ipad6(), mode));
        assert!(matches!(s, State::Found { mode: m, .. } if m == mode) && e.is_empty(), "{mode:?}");
        let (d, k) = view(App::Installer, &s);
        assert_eq!((k, d.screen, d.glyph), (ScreenKind::Found, Screen::Lit, Glyph::Check));
    }
}

#[test]
fn found_says_what_comes_next_by_mode_and_helper() {
    use rules::{found, Next, OptionsFor};
    let app = App::Installer;
    let options = Options::default();
    let ipad = on(ipad6(), "16.5");
    let f = found(app, &options, &ipad, UsbMode::Normal, false);
    assert_eq!((f.next, f.can_continue, f.can_skip, f.options), (Next::RoomAfterRestart, true, true, Some(OptionsFor::Helper)));
    assert!(!f.version_question && !f.board_notice);
    // Dopamine chosen in the Options.
    let dopamine = Options { helper: Some(Helper::Dopamine), ..Options::default() };
    assert_eq!(found(app, &dopamine, &ipad, UsbMode::Normal, false).next, Next::RoomWithHelperApp);
    // Recovery and DFU mode: the version is asked.
    let f = found(app, &options, &ipad6(), UsbMode::Recovery, false);
    assert_eq!((f.next, f.version_question), (Next::RoomGuided, true));
    let f = found(app, &options, &ipad6(), UsbMode::Dfu, false);
    assert_eq!((f.next, f.version_question), (Next::RoomFromDfu, true));
    // Pwned DFU mode: the install, or making room first.
    let f = found(app, &options, &ipad6(), UsbMode::PwnedDfu, false);
    assert_eq!((f.next, f.can_make_room, f.can_skip, f.options), (Next::Install, true, false, Some(OptionsFor::Start)));
    // Nothing to press where the installer can't go on.
    for mode in [UsbMode::Pongo, UsbMode::M1n1] {
        let f = found(app, &options, &ipad6(), mode, false);
        assert_eq!((f.next, f.can_continue, f.can_skip), (Next::RestartNormally, false, false));
    }
    assert_eq!(found(app, &options, &ipad6(), UsbMode::Installed, false).next, Next::LinuxRunning);
    // `orchard dfu enter` on Orchard Linux: a RAM payload or an installed
    // system goes on (into recovery mode); the install system shows the
    // button steps; neither gets the installer's "shut down Linux" advice.
    let stop = Options { stop_in_dfu: true, ..Options::default() };
    let f = found(App::Launcher, &stop, &ipad6(), UsbMode::Installed, false);
    assert_eq!((f.next, f.can_continue), (Next::LinuxSteps, true));
    let f = found(App::Launcher, &stop, &ipad6(), UsbMode::Install, false);
    assert_eq!((f.next, f.can_continue), (Next::LinuxSteps, false));
    // The launcher starts what is installed.
    let f = found(App::Launcher, &options, &ipad, UsbMode::Normal, false);
    assert_eq!((f.next, f.can_skip, f.options), (Next::StartSystem, false, Some(OptionsFor::Start)));
}

#[test]
fn a_chip_only_a_board_gets_into_says_so_and_takes_dopamine() {
    use rules::{found, Next};
    let app = App::Installer;
    let options = Options::default();
    let phone = on(xr(), "16.5");
    let f = found(app, &options, &phone, UsbMode::Normal, false);
    assert_eq!((f.next, f.board_notice), (Next::RoomWithHelperApp, true));
    // Plain DFU mode leads nowhere on it.
    let f = found(app, &options, &xr(), UsbMode::Dfu, false);
    assert_eq!((f.next, f.can_continue, f.board_notice), (Next::RestartNormally, false, true));
    // Pwned: no notice any more.
    assert!(!found(app, &options, &xr(), UsbMode::PwnedDfu, false).board_notice);
    // A version Dopamine doesn't take: nothing works.
    let f = found(app, &options, &on(xr(), "26.1"), UsbMode::Normal, false);
    assert_eq!((f.next, f.can_continue), (Next::VersionUnsupported, false));
    let (s, _) = update(app, State::start(), seen(on(xr(), "26.1"), UsbMode::Normal));
    assert_eq!(view(app, &s), (DeviceView { glyph: Glyph::Sad, ..view(app, &s).0 }, ScreenKind::VersionUnsupported));
}

#[test]
fn the_helper_follows_the_version() {
    use rules::{default_helper, helper_fit, Fit};
    assert_eq!(default_helper(&on(ipad6(), "17.7")), Some(Helper::Palera1n));
    assert_eq!(default_helper(&on(ipad6(), "14.8")), Some(Helper::Checkra1n));
    assert_eq!(default_helper(&on(xr(), "18.3.2")), Some(Helper::Dopamine));
    assert_eq!(default_helper(&on(xr(), "18.7.2")), None);
    // The user's answer in place of the version.
    assert_eq!(default_helper(&Device { os: OsVersion::Below15, ..ipad6() }), Some(Helper::Checkra1n));
    assert_eq!(default_helper(&Device { os: OsVersion::AtLeast15, ..ipad6() }), Some(Helper::Palera1n));
    // Dopamine's ranges end: without the exact version it is offered and
    // checked later.
    assert_eq!(helper_fit(&ipad6(), Helper::Dopamine), Fit::Later);
    assert_eq!(helper_fit(&Device { os: OsVersion::Below15, ..ipad6() }, Helper::Dopamine), Fit::No);
    assert_eq!(helper_fit(&on(ipad6(), "19.0"), Helper::Dopamine), Fit::No);
    assert_eq!(default_helper(&xr()), Some(Helper::Dopamine));
    // A choice that can't work falls back to the default.
    let checkra1n = Options { helper: Some(Helper::Checkra1n), ..Options::default() };
    assert_eq!(rules::helper(&checkra1n, &on(ipad6(), "17.7")), Some(Helper::Palera1n));
}

/// Amethyst where the data puts it: ahead of checkra1n within its versions,
/// checkra1n after them; the answer "12 to 14" may still be one of them.
#[test]
fn amethyst_takes_its_versions_in_the_datas_order() {
    use rules::{default_helper, helper_fit, Fit};
    assert_eq!(default_helper(&on(ipad6(), "13.5")), Some(Helper::Amethyst));
    assert_eq!(default_helper(&on(ipad6(), "12.0")), Some(Helper::Amethyst));
    assert_eq!(default_helper(&on(ipad6(), "14.2")), Some(Helper::Checkra1n));
    assert_eq!(helper_fit(&on(ipad6(), "16.5"), Helper::Amethyst), Fit::No);
    let below15 = Device { os: OsVersion::Below15, ..ipad6() };
    assert_eq!(helper_fit(&below15, Helper::Amethyst), Fit::Later);
    assert_eq!(default_helper(&below15), Some(Helper::Checkra1n));
    // Where checkra1n doesn't reach (an A12), it is the one that may.
    let a12 = Device { routes: Routes { access: vec![Access { named: false, helper: Helper::Amethyst, versions: vec![(v("12.0"), Some(v("13.7")))] }], boot: vec![Start::Ibss], kdfu: false, from_dfu: false }, ..below15 };
    assert_eq!(default_helper(&a12), Some(Helper::Amethyst));
    // Chosen where it can't work: the default.
    let amethyst = Options { helper: Some(Helper::Amethyst), ..Options::default() };
    assert_eq!(rules::helper(&amethyst, &on(ipad6(), "14.2")), Some(Helper::Checkra1n));
    assert_eq!(rules::helper(&amethyst, &on(ipad6(), "13.5")), Some(Helper::Amethyst));
}

#[test]
fn from_pwned_dfu_only_ibss_starts() {
    use rules::{start, start_fits};
    let options = Options::default();
    // iBSS is the default where the device takes it; palera1n when chosen.
    assert_eq!(start(&options, &ipad6(), false), Some(Start::Ibss));
    let palera1n = Options { start: Some(Start::Palera1n), ..Options::default() };
    assert_eq!(start(&palera1n, &ipad6(), false), Some(Start::Palera1n));
    assert_eq!(start(&palera1n, &ipad6(), true), Some(Start::Ibss));
    assert_eq!(start(&options, &ipad6(), true), Some(Start::Ibss));
    assert!(!start_fits(&ipad6(), Start::Palera1n, true));
    assert_eq!(start(&options, &xr(), true), Some(Start::Ibss));
    assert!(xr().routes.needs_pwned() && !ipad6().routes.needs_pwned());
    let ibss = Options { start: Some(Start::Ibss), ..Options::default() };
    assert_eq!(start(&ibss, &ipad6(), false), Some(Start::Ibss));
}

#[test]
fn the_options_grey_what_cannot_work_and_keep_their_rows() {
    use rules::{options, OptionsFor};
    let defaults = Options::default();
    let o = options(OptionsFor::Helper, &defaults, &on(ipad6(), "16.5"), false, true);
    let helper = |h| *o.helpers.iter().find(|c| c.value == h).unwrap();
    assert!(helper(Helper::Palera1n).selected && helper(Helper::Dopamine).available && !helper(Helper::Checkra1n).available);
    assert!(o.palera1n_enabled && o.port_reset_enabled && o.busy_cpu_enabled);
    // Dopamine: the rows stay, disabled.
    let dopamine = Options { helper: Some(Helper::Dopamine), ..Options::default() };
    let o = options(OptionsFor::Helper, &dopamine, &on(ipad6(), "16.5"), false, true);
    assert!(o.port_reset_shown && !o.palera1n_enabled && !o.port_reset_enabled && !o.busy_cpu_enabled);
    // macOS has neither Linux row.
    let o = options(OptionsFor::Helper, &defaults, &on(ipad6(), "16.5"), false, false);
    assert!(!o.port_reset_shown && !o.busy_cpu_shown);
    // The device's default start first and highlighted; the others after it.
    let o = options(OptionsFor::Start, &defaults, &ipad6(), false, true);
    assert_eq!(o.starts.iter().map(|c| (c.value, c.selected)).collect::<Vec<_>>(), vec![(Start::Ibss, true), (Start::Palera1n, false), (Start::Checkra1n, false)]);
    assert!(!o.palera1n_enabled);
    let chosen = Options { start: Some(Start::Checkra1n), ..Options::default() };
    let o = options(OptionsFor::Start, &chosen, &ipad6(), false, true);
    assert_eq!(o.starts.iter().map(|c| (c.value, c.selected)).collect::<Vec<_>>(), vec![(Start::Ibss, false), (Start::Palera1n, false), (Start::Checkra1n, true)]);
    // On the XR iBSS alone, the others greyed after it.
    let o = options(OptionsFor::Start, &defaults, &xr(), true, true);
    assert_eq!(o.starts.iter().map(|c| (c.value, c.available)).collect::<Vec<_>>(), vec![(Start::Ibss, true), (Start::Palera1n, false), (Start::Checkra1n, false)]);
    // Starting from pwned DFU mode.
    let o = options(OptionsFor::Start, &defaults, &ipad6(), true, true);
    assert_eq!(o.starts.iter().filter(|c| c.available).map(|c| c.value).collect::<Vec<_>>(), vec![Start::Ibss]);
    assert!(!o.palera1n_enabled);
    // The Linux rows go with every tool through DFU mode, not with palera1n.
    assert!(o.port_reset_enabled && o.busy_cpu_enabled);
    let checkra1n = options(OptionsFor::Helper, &defaults, &on(ipad6(), "14.8"), false, true);
    assert!(!checkra1n.palera1n_enabled && checkra1n.port_reset_enabled && checkra1n.busy_cpu_enabled);
    // Amethyst: a choice of its own, taken within its versions, and like
    // Dopamine no tool through DFU mode.
    let o = options(OptionsFor::Helper, &defaults, &on(ipad6(), "13.5"), false, true);
    let helper = |h| *o.helpers.iter().find(|c| c.value == h).unwrap();
    assert!(helper(Helper::Amethyst).selected && helper(Helper::Checkra1n).available && !helper(Helper::Dopamine).available);
    assert!(!o.palera1n_enabled && !o.port_reset_enabled && !o.busy_cpu_enabled);
    assert!(!options(OptionsFor::Helper, &defaults, &on(ipad6(), "16.5"), false, true).helpers.iter().any(|c| c.value == Helper::Amethyst && c.available));
}

#[test]
fn the_version_question_is_kept_and_never_overrides_what_the_device_said() {
    let app = App::Installer;
    let (s, _) = run(app, State::start(), vec![dfu(ipad6()), Event::SelectVersion(OsVersion::Below15)]);
    assert!(matches!(&s, State::Found { device, .. } if device.os == OsVersion::Below15));
    // Seen again without a version of its own: the answer stays.
    let (s, _) = update(app, s, seen(ipad6(), UsbMode::Recovery));
    assert!(matches!(&s, State::Found { device, mode: UsbMode::Recovery, .. } if device.os == OsVersion::Below15));
    let known = update(app, State::start(), seen(on(ipad6(), "16.5"), UsbMode::Normal)).0;
    let (s, _) = update(app, known, Event::SelectVersion(OsVersion::Below15));
    assert!(matches!(&s, State::Found { device, .. } if device.os == OsVersion::Exact(v("16.5"))));
}

/// An iPad mini 3: an A7, where only checkra1n gets in (iOS 12 to 14.8.1).
fn mini3() -> Device {
    Device {
        id: DeviceId("0x7F5F".into()),
        board: "j85m".into(),
        name: "iPad mini 3 (Wi-Fi)".into(),
        routes: Routes {
            access: vec![Access { named: false, helper: Helper::Checkra1n, versions: vec![(v("12.0"), Some(v("14.8.1")))] }],
            boot: vec![Start::Checkra1n, Start::Ibss],
            kdfu: false,
            from_dfu: false,
        },
        ..ipad6()
    }
}

#[test]
fn a_chip_whose_routes_all_end_below_15_is_asked_its_version_in_dfu_and_recovery_mode() {
    use rules::{found, helper, Next};
    let app = App::Installer;
    let options = Options::default();
    // Unanswered: asked, not turned away before the question.
    for mode in [UsbMode::Dfu, UsbMode::Recovery] {
        let f = found(app, &options, &mini3(), mode, false);
        assert_ne!(f.next, Next::VersionUnsupported, "{mode:?}");
        assert!(f.can_continue && f.version_question, "{mode:?}");
    }
    assert_eq!(helper(&options, &mini3()), Some(Helper::Checkra1n));
    // "12 to 14": checkra1n.
    let (s, _) = run(app, State::start(), vec![dfu(mini3()), Event::SelectVersion(OsVersion::Below15)]);
    assert_ne!(kind(app, &s), ScreenKind::VersionUnsupported);
    // "15 or later": nothing gets in, and it says so.
    let later = Device { os: OsVersion::AtLeast15, ..mini3() };
    assert_eq!(found(app, &options, &later, UsbMode::Dfu, false).next, Next::VersionUnsupported);
    // iOS says a version past checkra1n's: the same.
    assert_eq!(found(app, &options, &on(mini3(), "15.0"), UsbMode::Normal, false).next, Next::VersionUnsupported);
    assert_eq!(found(app, &options, &on(mini3(), "12.5.5"), UsbMode::Normal, false).next, Next::RoomAfterRestart);
}

#[test]
fn unsupported_device_gets_its_own_screen() {
    let (s, _) = update(App::Installer, State::start(), seen(ipad8(), UsbMode::Normal));
    assert_eq!(kind(App::Installer, &s), ScreenKind::Unsupported);
    assert_eq!(view(App::Installer, &s).0.glyph, Glyph::Sad);
}

#[test]
fn several_devices_ask_to_unplug_until_one_is_left() {
    let (s, _) = run(App::Installer, State::start(), vec![seen(ipad6(), UsbMode::Normal), dfu(ipad7())]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Several);
    let (s, _) = update(App::Installer, s, Event::Detached { id: ipad7().id });
    assert!(matches!(s, State::Found { ref device, mode: UsbMode::Normal, .. } if device.id == ipad6().id));
}

#[test]
fn unplugging_the_found_device_goes_back_to_connect() {
    let (s, _) = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Detached { id: ipad6().id }]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Connect);
}

#[test]
fn continue_from_ios_restarts_into_recovery_and_the_guided_run_follows() {
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let (s, e) = run(app, State::start(), vec![seen(ipad.clone(), UsbMode::Normal), Event::Continue]);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad.id.clone())]);
    assert!(matches!(&s, State::DfuAgain { why: Again::Prepare, recovery: None, .. }));
    // The steps are up while it restarts; the device is busy.
    assert_eq!(view(app, &s), (DeviceView { glyph: Glyph::Spinner, ..view(app, &s).0 }, ScreenKind::DfuAgain));
    // Off USB on its way: nothing changes.
    let (s, e) = update(app, s, Event::Detached { id: ipad.id.clone() });
    assert!(e.is_empty() && matches!(s, State::DfuAgain { .. }));
    // In recovery mode: the run, waiting for Start, and the device set to
    // start normally again (auto-boot) at once.
    let (s, e) = update(app, s, recovery(ipad6()));
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad.id.clone())]);
    assert_eq!(phase(&s), Some(recovery::Phase::ready()));
    assert!(matches!(&s, State::DfuAgain { device, .. } if device.os == OsVersion::Exact(v("16.5"))), "the version it told stays");
    // DFU mode: the helper is started.
    let s = run(app, s, vec![Event::Continue, Event::Timeout, Event::Timeout, Event::Detached { id: ipad.id.clone() }, Event::Timeout]).0;
    let (s, e) = update(app, s, dfu(ipad6()));
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad.id)]);
    assert_eq!(kind(app, &s), ScreenKind::WaitingForIpados);
}

#[test]
fn a_device_that_cannot_be_sent_into_recovery_says_why_until_it_goes() {
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let mut flow = Flow::new();
    for event in [seen(ipad.clone(), UsbMode::Normal), Event::Continue, Event::RecoveryFailed("the device has not trusted this computer".into())] {
        flow = step(app, flow, event).0;
    }
    assert!(flow.enter_problem.is_some());
    // It leaves iOS: on its way.
    let (flow, _) = step(app, flow, Event::Detached { id: ipad.id.clone() });
    assert!(flow.enter_problem.is_none());
}

#[test]
fn continue_from_recovery_starts_at_the_steps_and_from_dfu_at_once() {
    let app = App::Installer;
    let (s, e) = run(app, State::start(), vec![recovery(ipad6()), Event::Continue]);
    // Only auto-boot is set before Start: a device put into DFU mode by hand
    // from here must still start its own iBoot normally (checkra1n on A7).
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad6().id)], "only auto-boot before Start");
    assert_eq!(phase(&s), Some(recovery::Phase::ready()));
    let (s, e) = run(app, State::start(), vec![dfu(ipad6()), Event::Continue]);
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad6().id)]);
    assert_eq!(kind(app, &s), ScreenKind::WaitingForIpados);
}

#[test]
fn auto_boot_failing_before_start_changes_nothing() {
    let app = App::Installer;
    let s = run_ready();
    let (after, e) = update(app, s.clone(), Event::RecoveryFailed("the device is no longer in recovery mode".into()));
    assert!(e.is_empty());
    assert_eq!(after, s, "no problem shown before Start");
}

#[test]
fn skip_needs_confirmation_then_leads_into_the_install() {
    let app = App::Installer;
    let (s, _) = run(app, State::start(), vec![dfu(ipad6()), Event::Skip]);
    assert_eq!(kind(app, &s), ScreenKind::SkipConfirmation);
    let (cancelled, _) = update(app, s.clone(), Event::CancelSkip);
    assert_eq!(kind(app, &cancelled), ScreenKind::Found);
    let (s, e) = update(app, s, Event::ConfirmSkip);
    assert_eq!(kind(app, &s), ScreenKind::CreateAccount);
    assert_eq!(e, vec![Effect::BootInstallEnv(ipad6().id)]);
    // From iOS: the round into DFU mode for the install.
    let (s, e) = run(app, State::start(), vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Skip, Event::ConfirmSkip]);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad6().id)]);
    assert!(matches!(s, State::DfuAgain { why: Again::Install, .. }));
    // Where the installer can't go on there is nothing to skip.
    let (s, _) = run(app, State::start(), vec![seen(ipad6(), UsbMode::Pongo), Event::Skip]);
    assert_eq!(kind(app, &s), ScreenKind::Found);
}

#[test]
fn a_device_asked_to_restart_goes_on_once_ios_runs() {
    let app = App::Installer;
    // Other modes bring the plain Found for iOS, with nothing started.
    let (s, e) = run(app, State::start(), vec![seen(ipad6(), UsbMode::Pongo), seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(matches!(s, State::Found { mode: UsbMode::Normal, restart: false, .. }) && e.is_empty());
    // "Make room first" from pwned DFU mode: asked to restart, then on.
    let (s, e) = run(app, State::start(), vec![seen(ipad6(), UsbMode::PwnedDfu), Event::MakeRoom]);
    assert!(matches!(s, State::Found { restart: true, .. }) && e.is_empty());
    assert_eq!(rules::found(app, &Options::default(), &ipad6(), UsbMode::PwnedDfu, true).next, rules::Next::RestartNormally);
    let (s, _) = update(app, s, Event::Detached { id: ipad6().id });
    assert_eq!(kind(app, &s), ScreenKind::Connect, "unplugged is unplugged");
    // iOS came up by itself: the round's screen, waiting for Start (or DFU
    // mode by hand); nothing restarts it before.
    let (s, e) = run(app, State::start(), vec![seen(ipad6(), UsbMode::PwnedDfu), Event::MakeRoom, seen(ipad6(), UsbMode::Recovery), seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(e.is_empty(), "{e:?}");
    assert!(matches!(s, State::DfuAgain { why: Again::Prepare, awaits_start: true, .. }));
    assert_eq!(update(app, s, Event::Continue).1, vec![Effect::EnterRecovery(ipad6().id)]);
}

#[test]
fn pwned_dfu_leads_into_the_install() {
    let app = App::Installer;
    let (s, e) = run(app, State::start(), vec![seen(xr(), UsbMode::PwnedDfu), Event::Continue]);
    assert_eq!(e, vec![Effect::BootInstallEnv(xr().id)]);
    assert_eq!(kind(app, &s), ScreenKind::CreateAccount);
    let mut flow = Flow::new();
    for event in [seen(ipad6(), UsbMode::PwnedDfu), Event::Continue] {
        flow = step(app, flow, event).0;
    }
    assert_eq!(flow.start_method(), Some(Start::Ibss), "nothing else starts from pwned DFU mode");
}

#[test]
fn usb_access_denied_shows_the_access_screen_from_anywhere() {
    let (s, e) = update(App::Installer, State::start(), Event::UsbAccessDenied);
    assert_eq!(kind(App::Installer, &s), ScreenKind::UsbAccess);
    assert!(e.is_empty(), "no password prompt until the user asks for it");
    let (s, e) = update(App::Installer, s, Event::Continue);
    assert_eq!(e, vec![Effect::RequestUsbAccess]);
    let (s, _) = update(App::Installer, s, Event::UsbAccessGranted);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Connect);
}

// ---- The helper app (Dopamine) ----

fn dopamine() -> Ctx {
    Ctx { options: Options { helper: Some(Helper::Dopamine), ..Options::default() }, at: Some(UsbMode::Normal), ..Ctx::default() }
}

#[test]
fn dopamine_signs_in_only_when_needed_then_waits_for_the_helper_app() {
    let app = App::Installer;
    let phone = on(xr(), "18.3.2");
    let (s, e) = run(app, State::start(), vec![seen(phone.clone(), UsbMode::Normal), Event::Continue]);
    assert_eq!(e, vec![Effect::InstallHelper(phone.id.clone())]);
    assert_eq!(view(app, &s), (DeviceView { glyph: Glyph::Spinner, ..view(app, &s).0 }, ScreenKind::HelperInstalling));
    // A signed copy is there, or a sign-in is stored: straight to the steps.
    assert_eq!(kind(app, &update(app, s.clone(), Event::HelperInstalled).0), ScreenKind::HelperSteps);
    // Else: the sign-in, the code, then the install again.
    let (s, _) = update(app, s, Event::HelperNeedsSignIn);
    assert_eq!(kind(app, &s), ScreenKind::HelperSignIn);
    assert!(update(app, s.clone(), Event::Continue).1.is_empty(), "nothing to send yet");
    let (s, e) = run(app, s, vec![Event::EditSignIn { apple_id: "me@example.com".into(), password: "secret".into() }, Event::Continue]);
    assert_eq!(e, vec![Effect::SignIn { apple_id: "me@example.com".into(), password: "secret".into() }]);
    assert!(update(app, s.clone(), Event::Continue).1.is_empty(), "one sign-in at a time");
    let (refused, _) = update(app, s.clone(), Event::SignInRefused("Apple didn't accept this Apple ID or password.".into()));
    assert!(matches!(&refused, State::HelperSignIn { problem: Some(_), busy: false, apple_id, .. } if apple_id.expose() == "me@example.com"));
    let (s, _) = update(app, s, Event::SignInNeedsCode);
    assert_eq!(kind(app, &s), ScreenKind::HelperCode);
    let (s, e) = run(app, s, vec![Event::EditCode("482913".into()), Event::Continue]);
    assert_eq!(e, vec![Effect::SubmitCode("482913".into())]);
    let (refused, _) = update(app, s.clone(), Event::CodeRefused("Apple didn't accept this code.".into()));
    assert!(matches!(refused, State::HelperCode { problem: Some(_), busy: false, .. }));
    let (s, e) = update(app, s, Event::SignedIn);
    assert_eq!(e, vec![Effect::InstallHelper(phone.id.clone())]);
    // It fails: the reason, and again.
    let (failed, _) = update(app, s.clone(), Event::HelperFailed("no room".into()));
    assert_eq!(view(app, &failed).1, ScreenKind::HelperInstallFailed);
    // Again only with the device there: off the cable the button waits.
    assert_eq!(update(app, failed.clone(), Event::Retry).1, vec![]);
    assert_eq!(update_with(app, &dopamine(), failed, Event::Retry).1, vec![Effect::InstallHelper(phone.id.clone())]);
    // The steps on the device: it restarts for Developer Mode; no time limit.
    let (s, _) = update(app, s, Event::HelperInstalled);
    assert!(crate::timeout(&s).is_none());
    let s = run(app, s, vec![Event::Detached { id: phone.id.clone() }, seen(phone.clone(), UsbMode::Normal)]).0;
    assert_eq!(kind(app, &s), ScreenKind::HelperSteps);
    // Lost on the device: it is installed again on request.
    assert_eq!(update(app, s.clone(), Event::Retry).1, vec![Effect::InstallHelperAgain(phone.id.clone())]);
    // The helper app answers: the split, as with any helper.
    let (s, _) = update(app, s, Event::IpadosReady { layout: fresh() });
    assert_eq!(kind(app, &s), ScreenKind::ChooseSplit);
}

/// Amethyst is a helper app as Dopamine is: no DFU mode, signed and
/// installed while iOS runs, then the same steps and the split.
#[test]
fn amethyst_takes_the_helper_app_path() {
    use rules::{found, Next};
    let app = App::Installer;
    let ipad = on(ipad6(), "13.5");
    assert_eq!(found(app, &Options::default(), &ipad, UsbMode::Normal, false).next, Next::RoomWithHelperApp);
    let (s, e) = run(app, State::start(), vec![seen(ipad.clone(), UsbMode::Normal), Event::Continue]);
    assert_eq!(e, vec![Effect::InstallHelper(ipad.id.clone())]);
    assert_eq!(kind(app, &s), ScreenKind::HelperInstalling);
    let (s, _) = update(app, s, Event::HelperInstalled);
    assert_eq!(kind(app, &s), ScreenKind::HelperSteps);
    // The device restarts once on the way (Amethyst's first run): the steps stay.
    let s = run(app, s, vec![Event::Detached { id: ipad.id.clone() }, seen(ipad.clone(), UsbMode::Normal)]).0;
    assert_eq!(kind(app, &s), ScreenKind::HelperSteps);
    let (s, _) = update(app, s, Event::IpadosReady { layout: fresh() });
    assert_eq!(kind(app, &s), ScreenKind::ChooseSplit);
    // Out of recovery mode the installer restarts it for the app; out of DFU
    // mode the user does.
    let ctx = Ctx { options: Options { helper: Some(Helper::Amethyst), ..Options::default() }, at: Some(UsbMode::Normal), ..Ctx::default() };
    let found = update(app, State::start(), recovery(Device { os: OsVersion::Exact(v("13.5")), ..ipad6() })).0;
    let (s, e) = update_with(app, &ctx, found, Event::Continue);
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad6().id), Effect::RestartFromRecovery(ipad6().id)]);
    assert_eq!(kind(app, &s), ScreenKind::Restarting);
    let found = update(app, State::start(), dfu(Device { os: OsVersion::Exact(v("13.5")), ..ipad6() })).0;
    let (s, e) = update_with(app, &ctx, found, Event::Continue);
    assert!(e.is_empty() && matches!(s, State::Found { restart: true, .. }));
}

#[test]
fn dopamine_needs_ios_running_the_installer_leaves_recovery_but_not_dfu() {
    let app = App::Installer;
    let ctx = dopamine();
    // Recovery mode: the installer restarts it, and goes on when iOS is up.
    let found = update(app, State::start(), recovery(ipad6())).0;
    let (s, e) = update_with(app, &ctx, found, Event::Continue);
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad6().id), Effect::RestartFromRecovery(ipad6().id)]);
    assert_eq!(kind(app, &s), ScreenKind::Restarting);
    assert!(crate::timeout(&s).is_some());
    let (slow, _) = update_with(app, &ctx, s.clone(), Event::Timeout);
    assert!(slow.slow() && crate::timeout(&slow).is_none());
    let (s, e) = update_with(app, &ctx, s, seen(on(ipad6(), "17.7"), UsbMode::Normal));
    assert_eq!(e, vec![Effect::InstallHelper(ipad6().id)]);
    assert_eq!(kind(app, &s), ScreenKind::HelperInstalling);
    // DFU mode: the user restarts it.
    let found = update(app, State::start(), dfu(ipad6())).0;
    let (s, e) = update_with(app, &ctx, found, Event::Continue);
    assert!(e.is_empty() && matches!(s, State::Found { restart: true, .. }));
    let (s, e) = update_with(app, &ctx, s, seen(on(ipad6(), "17.7"), UsbMode::Normal));
    assert_eq!(e, vec![Effect::InstallHelper(ipad6().id)]);
    assert_eq!(kind(app, &s), ScreenKind::HelperInstalling);
}

#[test]
fn dopamine_chosen_after_palera1n_failed_leaves_the_round_into_dfu() {
    let app = App::Installer;
    let ipad = on(ipad6(), "15.8.6");
    let palera1n_failed = |flow: Flow| {
        // palera1n by default: into DFU mode, its start, and iPadOS again.
        let (flow, _) = step(app, flow, seen(ipad.clone(), UsbMode::Normal));
        let (flow, _) = step(app, flow, Event::Continue);
        let (flow, _) = step(app, flow, dfu(ipad6()));
        assert_eq!(kind(app, &flow.state), ScreenKind::WaitingForIpados);
        let (flow, _) = step(app, flow, Event::ChainFailed("it restarted normally instead".into()));
        let (flow, _) = step(app, flow, seen(ipad.clone(), UsbMode::Normal));
        assert!(matches!(flow.state, State::DfuAgain { why: Again::RetryPrepare, .. }));
        flow
    };
    let dopamine = Options { helper: Some(Helper::Dopamine), ..Options::default() };
    // Another choice there changes nothing yet.
    let flow = palera1n_failed(Flow::new());
    let (flow, e) = step(app, flow, Event::SetOptions(Options { helper: Some(Helper::Checkra1n), ..Options::default() }));
    assert!(e.is_empty() && matches!(flow.state, State::DfuAgain { .. }));
    // Dopamine: found again as it is (iPadOS), and Continue takes the app.
    let (flow, e) = step(app, palera1n_failed(Flow::new()), Event::SetOptions(dopamine.clone()));
    assert!(e.is_empty() && flow.start_problem.is_none());
    assert!(matches!(&flow.state, State::Found { mode: UsbMode::Normal, restart: false, .. }));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::InstallHelper(ipad.id.clone())]);
    assert_eq!(kind(app, &flow.state), ScreenKind::HelperInstalling);
    // Already in recovery mode: the installer restarts it for the app.
    let (flow, _) = step(app, palera1n_failed(Flow::new()), recovery(ipad6()));
    let (flow, _) = step(app, flow, Event::SetOptions(dopamine.clone()));
    assert!(matches!(&flow.state, State::Found { mode: UsbMode::Recovery, .. }));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad.id.clone()), Effect::RestartFromRecovery(ipad.id.clone())]);
    // The choice stays through Start over.
    assert_eq!(flow.options, dopamine);
}

#[test]
fn a_version_dopamine_does_not_take_is_caught_once_ios_tells_it() {
    let app = App::Installer;
    let found = update(app, State::start(), recovery(xr())).0;
    let (s, _) = update_with(app, &dopamine(), found, Event::Continue);
    let (s, e) = update_with(app, &dopamine(), s, seen(on(xr(), "26.1"), UsbMode::Normal));
    assert!(e.is_empty());
    assert_eq!(view(app, &s).1, ScreenKind::VersionUnsupported);
}

#[test]
fn checkra1ns_helper_app_is_taken_off_after_the_split() {
    let app = App::Installer;
    let splitting = State::Splitting { device: on(ipad6(), "14.8"), omarchy_gb: 64, link: Link::Up, reopened: false, progress: None };
    let (_, e) = update(app, splitting, Event::SplitFinished { ok: true });
    assert!(e.contains(&Effect::RemoveHelper(ipad6().id)), "{e:?}");
    let splitting = State::Splitting { device: on(ipad6(), "16.5"), omarchy_gb: 64, link: Link::Up, reopened: false, progress: None };
    let (_, e) = update(app, splitting, Event::SplitFinished { ok: true });
    assert!(!e.iter().any(|e| matches!(e, Effect::RemoveHelper(_))), "{e:?}");
}

#[test]
fn a_round_that_begins_in_the_install_system_waits_for_the_users_restart() {
    let app = App::Installer;
    let ctx = Ctx { at: Some(UsbMode::Install), ..Ctx::default() };
    let (s, e) = update_with(app, &ctx, State::InstallFailed { device: ipad6() }, Event::Retry);
    assert!(e.is_empty(), "the installer can't restart it from there");
    assert!(matches!(s, State::DfuAgain { why: Again::Retry, seen: Some(UsbMode::Install), .. }));
    assert!(rules::user_restarts(UsbMode::Install) && !rules::user_restarts(UsbMode::Normal));
    // iPadOS comes up: Start sends it into recovery mode (nothing before),
    // and the guided run waits there for Start again.
    let (s, e) = update(app, s, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert!(e.is_empty() && matches!(s, State::DfuAgain { awaits_start: true, .. }), "{e:?}");
    let (s, e) = update(app, s, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad6().id)]);
    assert_eq!(phase(&update(app, s, recovery(ipad6())).0), Some(recovery::Phase::ready()));
    // The same for storage that isn't prepared.
    let (s, e) = update_with(app, &ctx, State::NotPrepared { device: ipad6(), env: None }, Event::Continue);
    assert!(e.is_empty() && matches!(s, State::DfuAgain { why: Again::Split, .. }));
}

// ---- The round into pwned DFU mode ----

/// The start of the install system ends with the device back in iOS (the
/// loader took over and restarted it): that is a start that didn't work,
/// not a wait.
#[test]
fn a_device_back_in_ios_while_the_install_system_starts_is_a_failed_start() {
    let app = App::Installer;
    // One the installer starts itself: the DFU round again, with why.
    let ipad = on(ipad6(), "17.7");
    let waiting = State::CreateAccount { device: ipad.clone(), account: Account::default(), env: None, erase_approved: false, slow: false };
    let (flow, e) = step(app, Flow { state: waiting, ..Flow::new() }, seen(ipad.clone(), UsbMode::Normal));
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, awaits_start: true, .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "Start (try again) restarts it, nothing else: {e:?}");
    assert_eq!(flow.start_problem.as_deref(), Some("it restarted normally instead"));
    // DFU mode by hand meanwhile: the start again.
    let (by_hand, _) = step(app, flow.clone(), Event::Detached { id: ipad.id.clone() });
    let (by_hand, e) = step(app, by_hand, dfu(ipad6()));
    assert!(matches!(by_hand.state, State::CreateAccount { env: None, .. }) && e.contains(&Effect::BootInstallEnv(ipad.id.clone())), "{e:?}");
    // Start: into recovery mode.
    let (_, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad.id.clone())]);
    // One only a board gets into: pwned DFU mode again, the try counted.
    let phone = on(xr(), "18.3.2");
    let waiting = State::CreateAccount { device: phone.clone(), account: Account::default(), env: None, erase_approved: false, slow: false };
    let (flow, e) = step(app, Flow { state: waiting, ..Flow::new() }, seen(phone.clone(), UsbMode::Normal));
    assert!(matches!(flow.state, State::WaitPwned { failed: 1, restarting: false, .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartIpad)), "{e:?}");
}

#[test]
fn a_device_only_a_board_gets_into_waits_for_pwned_dfu_however_often() {
    let app = App::Installer;
    let phone = on(xr(), "18.3.2");
    let ctx = Ctx { at: Some(UsbMode::Normal), ..Ctx::default() };
    let done = State::SplitDone { device: phone.clone(), omarchy_gb: 32 };
    let (s, e) = update_with(app, &ctx, done, Event::Continue);
    assert_eq!(e, vec![Effect::RestartIpad], "out of the helper's iOS, where the board can't take it");
    assert!(matches!(s, State::WaitPwned { failed: 0, left: false, restarting: true, .. }));
    // Its own restart is no try.
    let s = run(app, s, vec![Event::Detached { id: phone.id.clone() }, seen(phone.clone(), UsbMode::Normal)]).0;
    assert!(matches!(s, State::WaitPwned { failed: 0, left: false, restarting: false, .. }));
    assert_eq!(kind(app, &s), ScreenKind::WaitPwned);
    assert!(crate::timeout(&s).is_none());
    // Whatever it passes through on its way is no result.
    let s = run(app, s, vec![Event::Detached { id: phone.id.clone() }, dfu(xr()), Event::Detached { id: phone.id.clone() }, recovery(xr())]).0;
    assert!(matches!(s, State::WaitPwned { failed: 0, left: true, .. }));
    // iOS again: that try didn't work. And again.
    let (s, e) = run(app, s, vec![seen(phone.clone(), UsbMode::Normal)]);
    assert!(matches!(s, State::WaitPwned { failed: 1, left: false, .. }));
    assert!(e.is_empty(), "the board takes it from iOS: nothing is restarted");
    let s = run(app, s, vec![seen(phone.clone(), UsbMode::Normal), Event::Detached { id: phone.id.clone() }, seen(phone.clone(), UsbMode::Normal)]).0;
    assert!(matches!(s, State::WaitPwned { failed: 2, .. }));
    // Pwned DFU mode: the install.
    let (s, e) = update(app, s, seen(xr(), UsbMode::PwnedDfu));
    assert_eq!(e, vec![Effect::BootInstallEnv(phone.id)]);
    assert_eq!(kind(app, &s), ScreenKind::CreateAccount);
}

// ---- 2 Prepare ----

fn choose_split(layout: Layout) -> State {
    run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Continue, Event::IpadosReady { layout }]).0
}

#[test]
fn continue_boots_ipados_with_the_overlay() {
    let (s, e) = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Continue]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::WaitingForIpados);
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad6().id)]);
    assert_eq!(view(App::Installer, &s).0.glyph, Glyph::Spinner);
}

#[test]
fn split_screen_hides_the_device_and_suggests_half() {
    let s = choose_split(fresh());
    let (d, k) = view(App::Installer, &s);
    assert!(!d.visible);
    assert_eq!(k, ScreenKind::ChooseSplit);
    assert!(matches!(s, State::ChooseSplit { omarchy_gb: 64, .. }), "half of 128 GB");
}

#[test]
fn an_existing_split_opens_at_its_current_size() {
    assert!(matches!(choose_split(split_before()), State::ChooseSplit { omarchy_gb: 64, .. }));
}

#[test]
fn little_room_and_no_room_are_their_own_screens() {
    let little = Layout { ipados_used_gb: 110, ..fresh() };
    assert_eq!(kind(App::Installer, &choose_split(little)), ScreenKind::ChooseSplitLittleRoom);
    let none = Layout { ipados_used_gb: 124, ..fresh() };
    let s = choose_split(none);
    assert_eq!(kind(App::Installer, &s), ScreenKind::ChooseSplitNoRoom);
    let (s, e) = run(App::Installer, s, vec![Event::Approve(true), Event::Continue]);
    assert!(e.is_empty(), "no room: Continue does nothing");
    assert_eq!(kind(App::Installer, &s), ScreenKind::ChooseSplitNoRoom);
}

#[test]
fn split_needs_approval_and_clamps_the_size() {
    let s = choose_split(fresh());
    let (s, e) = update(App::Installer, s, Event::Continue);
    assert!(e.is_empty(), "not approved yet");
    let (s, _) = update(App::Installer, s, Event::SetOmarchySize(500));
    assert!(matches!(s, State::ChooseSplit { omarchy_gb: 86, .. }), "clamped to what iPadOS can spare");
    let (s, e) = run(App::Installer, s, vec![Event::Approve(true), Event::Continue]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Splitting);
    assert_eq!(e, vec![Effect::StartSplit { omarchy_gb: 86 }]);
}

fn splitting() -> State {
    run(App::Installer, choose_split(fresh()), vec![Event::Approve(true), Event::Continue]).0
}

#[test]
fn unplug_during_split_asks_to_reconnect_in_red() {
    let (s, _) = update(App::Installer, splitting(), Event::Detached { id: ipad6().id });
    let (d, k) = view(App::Installer, &s);
    assert_eq!(k, ScreenKind::Reconnect);
    assert_eq!((d.tint, d.glyph, d.rings), (Tint::Error, Glyph::Unplugged, true));
}

#[test]
fn replug_into_the_running_companion_never_restarts_dfu() {
    let (s, e) = run(
        App::Installer,
        splitting(),
        vec![Event::Detached { id: ipad6().id }, Event::Attached { device: ipad6(), mode: UsbMode::Normal }],
    );
    assert_eq!(kind(App::Installer, &s), ScreenKind::Splitting);
    assert!(e.is_empty());
}

#[test]
fn a_device_that_reset_during_the_split_must_be_checked_from_dfu() {
    let (s, _) = run(App::Installer, splitting(), vec![Event::Detached { id: ipad6().id }, dfu(ipad6())]);
    assert!(matches!(s, State::DfuAgain { why: Again::CheckSplit, .. }));
    let (s, e) = update(App::Installer, s, dfu(ipad6()));
    assert_eq!(kind(App::Installer, &s), ScreenKind::WaitingForIpados);
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad6().id)]);
}

#[test]
fn reopening_the_app_resumes_a_running_split() {
    let (s, _) = update(App::Installer, State::start(), Event::SplitRunning { device: ipad6(), omarchy_gb: 32 });
    assert_eq!(kind(App::Installer, &s), ScreenKind::SplittingReopened);
}

#[test]
fn finished_split_then_dfu_again_for_install() {
    let (s, e) = update(App::Installer, splitting(), Event::SplitFinished { ok: true });
    assert_eq!(kind(App::Installer, &s), ScreenKind::SplitDone);
    assert_eq!(e, vec![Effect::Notify("The storage is split.".into())]);
    // The device still runs iPadOS: the installer sends it into recovery
    // mode, and the steps are up while it restarts.
    let ctx = Ctx { at: Some(UsbMode::Normal), ..Ctx::default() };
    let (s, e) = update_with(App::Installer, &ctx, s, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad6().id)]);
    assert!(matches!(s, State::DfuAgain { why: Again::Install, .. }));
    let (d, k) = view(App::Installer, &s);
    assert_eq!(k, ScreenKind::DfuAgain);
    assert!(d.visible && d.glyph == Glyph::Spinner, "the device slides back in, busy");
}

// ---- 3 Install ----

fn create_account() -> State {
    let s = run(App::Installer, splitting(), vec![Event::SplitFinished { ok: true }, Event::Continue]).0;
    update(App::Installer, s, dfu(ipad6())).0
}

fn installed_layout() -> Layout {
    Layout { total_gb: 128, ipados_gb: 96, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] }
}

#[test]
fn install_env_boots_while_the_account_is_filled_in() {
    let s = create_account();
    assert_eq!(kind(App::Installer, &s), ScreenKind::CreateAccount);
    let (s, e) = update(App::Installer, s, Event::EnvReady { layout: installed_layout() });
    assert_eq!(e, vec![Effect::PrepareInstall], "writing starts before Install is pressed");
    let (s, e) = run(App::Installer, s, vec![Event::EditAccount(account()), Event::Continue]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Installing);
    assert_eq!(e, vec![Effect::StartInstall(account())]);
}

#[test]
fn account_needs_matching_repeats() {
    let mut a = account();
    a.pin_again = "654321".into();
    let s = run(App::Installer, create_account(), vec![Event::EnvReady { layout: installed_layout() }]).0;
    let (s, e) = run(App::Installer, s, vec![Event::EditAccount(a), Event::Continue]);
    assert!(e.is_empty());
    assert_eq!(kind(App::Installer, &s), ScreenKind::CreateAccount);
}

#[test]
fn partitions_to_erase_are_confirmed_on_install_not_while_typing() {
    let s = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Skip, Event::ConfirmSkip]).0;
    let (s, e) = update(App::Installer, s, Event::EnvReady { layout: split_before() });
    assert_eq!(kind(App::Installer, &s), ScreenKind::CreateAccount, "the form stays");
    assert!(e.is_empty(), "nothing written yet");
    let (s, e) = run(App::Installer, s, vec![Event::EditAccount(account()), Event::Continue]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::ConfirmErase);
    assert!(e.is_empty());
    let (s, e) = update(App::Installer, s, Event::Continue);
    assert!(e.is_empty(), "not approved");
    // Cancel: back to the form with the account kept.
    let (back, _) = update(App::Installer, s.clone(), Event::Cancel);
    assert!(matches!(&back, State::CreateAccount { account: a, erase_approved: false, .. } if *a == account()));
    let (s, e) = run(App::Installer, s, vec![Event::Approve(true), Event::Continue]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Installing);
    assert_eq!(e, vec![Effect::PrepareInstall, Effect::StartInstall(account())]);
}

#[test]
fn the_install_never_overtakes_a_preparation_waiting_for_its_files() {
    let skip = vec![Event::Started, dfu(ipad6()), Event::Skip, Event::ConfirmSkip];
    let (flow, _) = steps(App::Installer, skip);
    let (flow, _) = step(App::Installer, flow, Event::EnvReady { layout: installed_layout() });
    assert!(flow.write_waiting);
    let (flow, _) = step(App::Installer, flow, Event::EditAccount(account()));
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::StartInstall(_))), "held behind the preparation");
    let mut flow = flow;
    for asset in [Asset::RootImage, Asset::PlatformLayer, Asset::Firmware] {
        flow = step(App::Installer, flow, Event::AssetReady(asset)).0;
    }
    let (_, e) = step(App::Installer, flow, Event::AssetReady(Asset::KernelPackage));
    assert_eq!(e, vec![Effect::PrepareInstall, Effect::StartInstall(account())]);
}

#[test]
fn skipped_split_without_room_leads_back_to_splitting() {
    let s = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Skip, Event::ConfirmSkip]).0;
    let (s, _) = update(App::Installer, s, Event::EnvReady { layout: fresh() });
    assert_eq!(kind(App::Installer, &s), ScreenKind::NotPrepared);
    assert_eq!(view(App::Installer, &s).0.tint, Tint::Error);
    let (s, _) = run(App::Installer, s, vec![Event::Continue, dfu(ipad6())]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::WaitingForIpados);
}

fn installing() -> State {
    let s = run(App::Installer, create_account(), vec![Event::EnvReady { layout: installed_layout() }]).0;
    run(App::Installer, s, vec![Event::EditAccount(account()), Event::Continue]).0
}

#[test]
fn install_reports_progress_and_starts_the_system() {
    let (s, _) = update(App::Installer, installing(), Event::InstallProgress(64));
    assert!(matches!(s, State::Installing { percent: 64, .. }));
    let (s, _) = update(App::Installer, s, Event::InstallFinished { ok: true });
    let (d, k) = view(App::Installer, &s);
    assert_eq!((k, d.glyph), (ScreenKind::Starting, Glyph::Wordmark));
}

/// 12.3b: the started system's ready line only changes the end screen's title.
#[test]
fn the_end_screen_says_ready_once_the_system_does() {
    let mut flow = Flow::new();
    flow.state = update(App::Installer, installing(), Event::InstallFinished { ok: true }).0;
    assert!(!flow.system_ready);
    let (flow, _) = step(App::Installer, flow, Event::SystemReady);
    assert!(flow.system_ready && matches!(flow.state, State::Starting { .. }));
    // Anywhere else it means nothing.
    let (other, _) = step(App::Installer, Flow::new(), Event::SystemReady);
    assert!(!other.system_ready);
}

/// The end screen signs in by the name the install wrote, else by the address.
#[test]
fn the_end_screen_signs_in_by_the_devices_name() {
    let mut flow = Flow::new();
    flow.state = installing();
    assert_eq!(ssh_command("tablet", flow.ssh_name.as_deref()), "ssh tablet@172.16.42.1");
    let (flow, _) = step(App::Installer, flow, Event::SshName("ipad-2".into()));
    assert!(matches!(flow.state, State::Installing { .. }), "the name changes no screen");
    let flow = Flow { state: update(App::Installer, flow.state.clone(), Event::InstallFinished { ok: true }).0, ..flow };
    assert_eq!(ssh_command("tablet", flow.ssh_name.as_deref()), "ssh ipad-2");
}

#[test]
fn unplug_during_install_reconnects_without_restarting() {
    let (s, e) = run(
        App::Installer,
        installing(),
        vec![Event::Detached { id: ipad6().id }, Event::Attached { device: ipad6(), mode: UsbMode::Normal }],
    );
    assert_eq!(kind(App::Installer, &s), ScreenKind::Installing);
    assert!(e.is_empty());
}

#[test]
fn failed_install_retries_from_dfu() {
    let (s, _) = update(App::Installer, installing(), Event::InstallFinished { ok: false });
    assert_eq!(kind(App::Installer, &s), ScreenKind::InstallFailed);
    let (s, e) = run(App::Installer, s, vec![Event::Retry, dfu(ipad6())]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::CreateAccount);
    assert_eq!(e, vec![Effect::BootInstallEnv(ipad6().id)]);
}

// ---- Launcher ----

fn entry(id: &str, title: &str, default: bool) -> Entry {
    Entry { id: id.into(), title: title.into(), kernel: "6.12.4".into(), default }
}

/// The launcher with the iPad found and Start pressed.
fn launching() -> State {
    run(App::Launcher, State::start(), vec![dfu(ipad6()), Event::Continue]).0
}

#[test]
fn launcher_starts_the_device_only_when_asked() {
    let (s, e) = update(App::Launcher, State::start(), dfu(ipad6()));
    assert!(matches!(s, State::Found { .. }) && e.is_empty(), "{e:?}");
    let (d, k) = view(App::Launcher, &s);
    assert_eq!((d.glyph, k), (Glyph::Check, ScreenKind::Found));
    // Seen again, and unplugged: still nothing started.
    let (s, e) = update(App::Launcher, s, dfu(ipad6()));
    assert!(matches!(s, State::Found { .. }) && e.is_empty(), "{e:?}");
    let (gone, e) = update(App::Launcher, s.clone(), Event::Detached { id: ipad6().id });
    assert!(matches!(gone, State::Connect) && e.is_empty());
    // Start.
    let (s, e) = update(App::Launcher, s, Event::Continue);
    assert_eq!(e, vec![Effect::ListEntries(ipad6().id)]);
    let (d, k) = view(App::Launcher, &s);
    assert_eq!((d.glyph, k), (Glyph::Spinner, ScreenKind::Launching));
    // A second press changes nothing.
    let (s, e) = update(App::Launcher, s, Event::Continue);
    assert!(matches!(s, State::Launching { .. }) && e.is_empty(), "{e:?}");
}

/// A device an earlier start left in Pongo: the launcher goes on from there
/// (m1n1 into that Pongo), with no restart and no DFU round (tools#164).
/// The installer and `orchard dfu enter` still ask for the restart.
#[test]
fn launcher_goes_on_from_a_device_left_in_pongo() {
    use rules::{found, Next, OptionsFor};
    let f = found(App::Launcher, &Options::default(), &ipad6(), UsbMode::Pongo, false);
    assert_eq!((f.next, f.can_continue, f.options, f.board_notice), (Next::StartSystem, true, Some(OptionsFor::Start), false));
    let (s, e) = run(App::Launcher, State::start(), vec![seen(ipad6(), UsbMode::Pongo), Event::Continue]);
    assert_eq!(e, vec![Effect::ListEntries(ipad6().id)]);
    assert_eq!(kind(App::Launcher, &s), ScreenKind::Launching);
    let stop = Options { stop_in_dfu: true, ..Options::default() };
    assert_eq!(found(App::Launcher, &stop, &ipad6(), UsbMode::Pongo, false).next, Next::RestartNormally);
    assert!(!found(App::Installer, &Options::default(), &ipad6(), UsbMode::Pongo, false).can_continue);
}

/// A device waiting in m1n1's proxy: the command line's installer
/// (Options::from_proxy, which SetOptions keeps) installs from there, as
/// from pwned DFU mode, with no DFU round; making room first restarts it.
/// The installer app, and a 32-bit board, still ask for the restart.
#[test]
fn the_command_line_installs_from_a_device_waiting_in_m1n1() {
    use rules::{found, Next, OptionsFor};
    let app = App::Installer;
    let proxy = Options { from_proxy: true, ..Options::default() };
    let f = found(app, &proxy, &ipad6(), UsbMode::M1n1, false);
    assert_eq!((f.next, f.can_continue, f.can_make_room, f.options, f.board_notice), (Next::Install, true, true, Some(OptionsFor::Start), false));
    assert_eq!(found(app, &Options::default(), &ipad6(), UsbMode::M1n1, false).next, Next::RestartNormally);
    assert_eq!(found(app, &proxy, &Device { arm: true, ..ipad6() }, UsbMode::M1n1, false).next, Next::RestartNormally);
    assert_eq!(found(App::Launcher, &proxy, &ipad6(), UsbMode::M1n1, false).next, Next::RestartNormally);

    let mut flow = Flow::new();
    flow.options.from_proxy = true;
    let (flow, _) = steps_in(app, flow, vec![seen(ipad6(), UsbMode::M1n1), Event::SetOptions(Options::default())]);
    assert!(flow.options.from_proxy);
    let (next, e) = step(app, flow.clone(), Event::Continue);
    assert_eq!(e, vec![Effect::BootInstallEnv(ipad6().id)]);
    assert!(matches!(next.state, State::CreateAccount { .. }), "{:?}", next.state);
    let (next, e) = step(app, flow, Event::MakeRoom);
    assert!(e.is_empty(), "{e:?}");
    assert!(matches!(next.state, State::Found { mode: UsbMode::M1n1, restart: true, .. }), "{:?}", next.state);
}

#[test]
fn the_replug_dialog_stays_while_the_launcher_starts_the_device() {
    let mut flow = Flow::new();
    flow.state = launching();
    let (flow, _) = step(App::Launcher, flow, Event::BootStalled);
    let (flow, _) = step(App::Launcher, flow, Event::Detached { id: ipad6().id });
    assert!(flow.boot_stalled);
}

#[test]
fn launcher_starts_a_single_entry_immediately() {
    let s = launching();
    let (s, e) = update(App::Launcher, s, Event::EntriesListed(vec![entry("omarchy-a-6.12.4", "Omarchy A", true)]));
    assert!(matches!(s, State::Starting { ref title, .. } if title == "Omarchy A"));
    assert_eq!(e, vec![Effect::BootEntry("omarchy-a-6.12.4".into())]);
}

#[test]
fn launcher_is_done_once_m1n1_goes_on_by_itself() {
    for picker in [false, true] {
        let flow = Flow { state: launching(), ..Flow::new() };
        let (flow, e) = step(App::Launcher, flow, Event::StartsByItself { picker });
        assert!(matches!(flow.state, State::Starting { .. }));
        assert!(flow.entry_started && flow.picker == picker);
        assert!(e.is_empty(), "the computer starts nothing more: {e:?}");
        // The device leaving USB, as it does now, starts nothing again.
        let (flow, e) = step(App::Launcher, flow, Event::Detached { id: ipad6().id });
        assert!(flow.entry_started, "still handed over");
        let starts = |e: &Effect| matches!(e, Effect::ListEntries(_) | Effect::BootEntry(_));
        assert!(!e.iter().any(starts), "{e:?}");
    }
}

#[test]
fn launcher_asked_to_ask_starts_no_single_entry_by_itself() {
    let (flow, _) = step(App::Launcher, Flow::new(), Event::AskEntry);
    let (flow, _) = step(App::Launcher, flow, dfu(ipad6()));
    let (flow, _) = step(App::Launcher, flow, Event::Continue);
    let (flow, e) = step(App::Launcher, flow, Event::EntriesListed(vec![entry("a", "Omarchy A", true)]));
    assert!(matches!(flow.state, State::ChooseEntry { ref entries, selected: 0, .. } if entries.len() == 1));
    assert!(e.is_empty());
    let (flow, e) = step(App::Launcher, flow, Event::Continue);
    assert!(matches!(flow.state, State::Starting { .. }));
    assert_eq!(e, vec![Effect::BootEntry("a".into())]);
}

#[test]
fn launcher_lets_the_user_choose_between_several_entries() {
    let s = launching();
    let entries = vec![entry("a", "Omarchy A", false), entry("b", "Omarchy A", true), entry("c", "Minimal Alpine", false)];
    let (s, _) = update(App::Launcher, s, Event::EntriesListed(entries));
    assert!(matches!(s, State::ChooseEntry { selected: 1, .. }), "the default is preselected");
    let (s, e) = run(App::Launcher, s, vec![Event::SelectEntry(2), Event::Continue]);
    assert!(matches!(s, State::Starting { ref title, .. } if title == "Minimal Alpine"));
    assert_eq!(e, vec![Effect::BootEntry("c".into())]);
}

#[test]
fn launcher_keeps_looking_while_the_chain_drops_the_device_off_usb() {
    // As on the iPad 6 (2026-11-23): palera1n's exploit re-enumerates the
    // device a few times while the chain runs. The screen stays, and the
    // chain is not started again.
    let s = launching();
    let (s, e) = run(App::Launcher, s, vec![Event::Detached { id: ipad6().id }, dfu(ipad6()), Event::Detached { id: ipad6().id }, dfu(ipad6())]);
    assert!(matches!(s, State::Launching { .. }), "still looking, not back to Start your device");
    assert!(!e.iter().any(|e| matches!(e, Effect::ListEntries(_))), "the chain runs once");
    let (s, _) = update(App::Launcher, s, Event::EntriesListed(vec![entry("a", "Omarchy A", true)]));
    assert!(matches!(s, State::Starting { .. }));
}

#[test]
fn launcher_with_nothing_installed_says_so() {
    let s = launching();
    let (s, _) = update(App::Launcher, s, Event::EntriesListed(vec![]));
    assert_eq!(kind(App::Launcher, &s), ScreenKind::NothingInstalled);
}

// ---- Assets ----

fn steps(app: App, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    steps_in(app, Flow::new(), events)
}

fn steps_in(app: App, flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut flow = flow;
    let mut effects = Vec::new();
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

#[test]
fn the_root_image_starts_at_launch_and_the_tools_with_the_device() {
    let (_, e) = steps(App::Installer, vec![Event::Started]);
    assert_eq!(fetches(&e), vec![Asset::RootImage], "which tools is the device's to say");
    // Done in the Options: the tools of what was chosen.
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    let (_, e) = step(App::Installer, flow, Event::OptionsDone);
    assert_eq!(fetches(&e), vec![Asset::Palera1n]);
    let (_, e) = steps(App::Installer, vec![Event::Started, Event::OptionsDone]);
    assert!(fetches(&e).iter().all(|a| *a != Asset::Palera1n), "no device, no tools yet");
}

#[test]
fn board_assets_start_once_the_board_is_known() {
    let (flow, e) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    assert_eq!(fetches(&e), vec![Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::Chain, Asset::KernelPackage, Asset::Palera1n]);
    let (_, again) = step(App::Installer, flow, Event::Skip);
    assert!(fetches(&again).is_empty(), "nothing starts twice");
}

#[test]
fn board_assets_start_over_for_a_board_told_apart_later() {
    // iOS names one model for N71 and N71m; DFU mode tells them apart.
    let (mut flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    for asset in assets::WITH_BOARD {
        flow = step(App::Installer, flow, Event::AssetReady(asset)).0;
    }
    let mut other = ipad6();
    other.board = "j71s".into();
    let (flow, e) = step(App::Installer, flow, dfu(other));
    assert_eq!(fetches(&e), vec![Asset::PlatformLayer, Asset::Firmware, Asset::Chain, Asset::KernelPackage]);
    assert_eq!(flow.assets.board.as_deref(), Some("j71s"));
}

#[test]
fn unsupported_devices_fetch_nothing_for_the_board() {
    let (_, e) = steps(App::Installer, vec![dfu(ipad8())]);
    assert!(fetches(&e).is_empty());
}

#[test]
fn continue_also_starts_the_overlay() {
    let (_, e) = steps(App::Installer, vec![dfu(ipad6()), Event::Continue]);
    assert!(fetches(&e).contains(&Asset::Overlay));
    assert!(!e.contains(&Effect::BootIpadosWithOverlay(ipad6().id)), "held until the overlay is built");
}

#[test]
fn writing_waits_for_the_system_and_the_boards_files() {
    let skip = vec![Event::Started, dfu(ipad6()), Event::Skip, Event::ConfirmSkip];
    let (flow, _) = steps(App::Installer, skip);
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: installed_layout() });
    assert!(!e.contains(&Effect::PrepareInstall), "assets are still downloading");
    assert!(flow.write_waiting);
    assert_eq!(flow.waiting_for(), Some(Asset::Palera1n));
    let (flow, e) = step(App::Installer, flow, Event::AssetReady(Asset::RootImage));
    assert!(e.is_empty());
    let (flow, e) = step(App::Installer, flow, Event::AssetReady(Asset::PlatformLayer));
    assert!(e.is_empty());
    let (flow, e) = step(App::Installer, flow, Event::AssetReady(Asset::Firmware));
    assert!(e.is_empty(), "the kernel package is still resolving");
    let (flow, e) = step(App::Installer, flow, Event::AssetReady(Asset::KernelPackage));
    assert_eq!(e, vec![Effect::PrepareInstall]);
    assert!(!flow.write_waiting);
}

#[test]
fn a_failed_asset_is_reported_and_retried() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    let (flow, _) = step(App::Installer, flow, Event::AssetFailed(Asset::Firmware, Cause::Network, "IPSW range request failed".into()));
    assert_eq!(flow.assets.failed(), Some((Asset::Firmware, Cause::Network, "IPSW range request failed")));
    let (flow, e) = step(App::Installer, flow, Event::RetryAssets);
    assert_eq!(e, vec![Effect::Fetch(Asset::Firmware)]);
    assert_eq!(flow.assets.failed(), None);
}

#[test]
fn only_a_network_failure_is_reported_as_a_download_problem() {
    let (title, text) = Cause::Network.copy("part of Omarchy");
    assert_eq!(title, "A download didn't work");
    assert!(text.contains("Check the internet connection"));
    // A recipe this installer can't read, as the n102 recipe was for 0.1.3.
    for cause in [Cause::Data, Cause::Other] {
        let (title, text) = cause.copy("part of Omarchy");
        assert!(!title.contains("download"), "{title}");
        assert!(!text.contains("Check the internet connection"), "{text}");
        assert!(text.contains("part of Omarchy"));
    }
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    let why = "devices/n102/firmware.json: invalid type: string \"n102ap\", expected a boolean";
    let (flow, _) = step(App::Installer, flow, Event::AssetFailed(Asset::Firmware, Cause::Data, why.into()));
    assert_eq!(flow.assets.failed(), Some((Asset::Firmware, Cause::Data, why)));
}

#[test]
fn palera1n_pins_cover_every_supported_host() {
    for (os, arch) in [("macos", "aarch64"), ("macos", "x86_64"), ("linux", "aarch64"), ("linux", "x86_64")] {
        let pin = assets::palera1n_pin(os, arch).expect("pinned");
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin.asset.ends_with(".dmg") || pin.asset.ends_with(".tar.gz"));
        assert!(pin.member.is_some());
    }
    assert!(assets::PALERA1N_RELEASE.ends_with("v3.0.0-beta.4"));
}

/// The access route needs checkra1n's loader and SSH server in iOS: only
/// 0.12.4 carries them, never the 0.1337.3 the launcher's start runs.
#[test]
fn the_checkra1n_access_route_runs_the_build_with_the_loader() {
    for (os, arch) in [("macos", "aarch64"), ("macos", "x86_64"), ("linux", "aarch64"), ("linux", "x86_64")] {
        let pin = assets::checkra1n_jailbreak_pin(os, arch).expect("pinned");
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin.asset.contains(pin.sha256), "checkra1n's download URLs carry the file's SHA-256");
        assert!(pin.asset.contains("0.12.4") || pin.asset.ends_with("/checkra1n"));
        assert_ne!(Some(pin.sha256), assets::checkra1n_pin(os, arch).map(|p| p.sha256));
        assert_eq!(pin.beside.is_empty(), os == "linux", "the macOS app loads libfatman.dylib from beside it");
    }
}

// ---- Waits, chain failures, other modes, records ----

#[test]
fn slow_ipados_boot_flags_the_wait_and_detaches_while_booting_are_ignored() {
    let (s, _) = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Continue, Event::Detached { id: ipad6().id }]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::WaitingForIpados, "re-enumeration while booting is normal");
    let (s, _) = update(App::Installer, s, Event::Timeout);
    assert!(s.slow());
}

#[test]
fn a_failed_ipados_boot_goes_back_to_dfu_and_retries_the_overlay() {
    let (s, _) = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Continue, Event::ChainFailed("palera1n exited".into())]);
    assert!(matches!(s, State::DfuAgain { why: Again::RetryPrepare, .. }));
    assert_eq!(kind(App::Installer, &s), ScreenKind::DfuAgain);
    let (s, e) = update(App::Installer, s, dfu(ipad6()));
    assert_eq!(kind(App::Installer, &s), ScreenKind::WaitingForIpados);
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad6().id)]);
}

#[test]
fn a_failed_install_env_boot_goes_back_to_dfu() {
    let (s, _) = update(App::Installer, create_account(), Event::ChainFailed("pongo did not answer".into()));
    assert!(matches!(s, State::DfuAgain { why: Again::Retry, .. }));
}

/// tools#426: the account was given while the install system started, the
/// start didn't work, and the retry from DFU mode did. The form opens with
/// the account given (the command line asks once and goes on with it), so
/// Install goes on: before, the account was gone and Continue did nothing,
/// and `orchard install` waited for good after staging the files.
#[test]
fn the_account_given_survives_a_start_that_did_not_work() {
    let app = App::Installer;
    let flow = Flow { state: create_account(), ..Flow::new() };
    let (flow, _) = step(app, flow, Event::EditAccount(account()));
    let (flow, _) = step(app, flow, Event::ChainFailed("palera1n did not finish".into()));
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }), "{:?}", flow.state);
    // Off USB and back in DFU mode: that can be the same, spent DFU
    // session enumerating anew, so nothing starts by itself (2026-12-31).
    // Start (Try again) does.
    let (flow, _) = step(app, flow, Event::Detached { id: ipad6().id });
    let (flow, effects) = step(app, flow, dfu(ipad6()));
    assert!(effects.is_empty() && matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Dfu), .. }), "{effects:?}");
    let (flow, effects) = step(app, flow, Event::Continue);
    assert_eq!(effects, vec![Effect::BootInstallEnv(ipad6().id)]);
    assert!(matches!(&flow.state, State::CreateAccount { account: a, env: None, .. } if *a == account()), "{:?}", flow.state);
    let (flow, _) = step(app, flow, Event::EnvReady { layout: installed_layout() });
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(matches!(flow.state, State::Installing { .. }), "{:?}", flow.state);
    assert!(effects.contains(&Effect::StartInstall(account())) || flow.start_waiting == Some(account()), "{effects:?}");
}

/// What the form holds is the user's: emptied, it stays empty; only a form
/// opened anew takes the account given before, and only for its device.
#[test]
fn the_account_given_is_kept_only_for_a_form_opened_anew_for_its_device() {
    let app = App::Installer;
    let flow = Flow { state: create_account(), ..Flow::new() };
    let (flow, _) = step(app, flow, Event::EditAccount(account()));
    let (flow, _) = step(app, flow, Event::EditAccount(Account::default()));
    assert!(matches!(&flow.state, State::CreateAccount { account: a, .. } if *a == Account::default()), "{:?}", flow.state);
    // Another device's form opens empty.
    let mut flow = flow;
    flow.answered = Some((ipad7(), account()));
    flow.state = State::DfuAgain { device: ipad6(), why: Again::Retry, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, _) = step(app, flow, dfu(ipad6()));
    assert!(matches!(&flow.state, State::CreateAccount { account: a, .. } if *a == Account::default()), "{:?}", flow.state);
}

#[test]
fn dfu_again_stays_while_the_device_passes_through_another_mode() {
    let s = run(App::Installer, splitting(), vec![Event::SplitFinished { ok: true }, Event::Continue]).0;
    let (s, _) = update(App::Installer, s, Event::Attached { device: ipad6(), mode: UsbMode::Normal });
    assert_eq!(kind(App::Installer, &s), ScreenKind::DfuAgain, "no switch, no replayed slide-in");
    let (s, _) = update(App::Installer, s, dfu(ipad6()));
    assert_eq!(kind(App::Installer, &s), ScreenKind::CreateAccount);
}

#[test]
fn a_split_the_engine_stopped_is_chosen_again_but_a_restart_needs_dfu() {
    // iPadOS still runs: back to choosing the split, with the layout as it is now.
    let (s, _) = update(App::Installer, splitting(), Event::SplitFinished { ok: false });
    assert!(matches!(s, State::WaitingForIpados { .. }));
    let (s, _) = update(App::Installer, s, Event::IpadosReady { layout: fresh() });
    assert_eq!(kind(App::Installer, &s), ScreenKind::ChooseSplit);
    // The link was lost (it may have restarted): DFU lets the installer look.
    let lost = update(App::Installer, splitting(), Event::Detached { id: ipad6().id }).0;
    let (s, _) = update(App::Installer, lost, Event::SplitFinished { ok: false });
    assert!(matches!(s, State::DfuAgain { why: Again::CheckSplit, .. }));
}

#[test]
fn records_are_written_for_resume_and_completion() {
    let (_, e) = update(App::Installer, installing(), Event::InstallFinished { ok: true });
    assert!(e.contains(&Effect::Notify("the system is installed.".into())));
    let (_, e) = update(App::Installer, splitting(), Event::SplitFinished { ok: false });
    assert!(e.is_empty());
}

#[test]
fn after_the_image_verified_a_lost_cable_is_fine_and_the_installed_system_ends_it() {
    let (s, _) = run(App::Installer, installing(), vec![Event::InstallProgress(40), Event::Streamed, Event::InstallStep("account".into())]);
    assert!(matches!(s, State::Installing { streamed: true, step: Some(ref st), .. } if st == "account"));
    let (s, _) = update(App::Installer, s, Event::Detached { id: ipad6().id });
    assert_eq!(kind(App::Installer, &s), ScreenKind::Installing, "no reconnect screen once streamed");
    let (s, e) = update(App::Installer, s, Event::Attached { device: ipad6(), mode: UsbMode::Installed });
    assert_eq!(kind(App::Installer, &s), ScreenKind::Starting);
    assert!(e.contains(&Effect::Notify("the system is installed.".into())));
}

#[test]
fn a_cut_off_stream_restarts_from_the_beginning_on_reconnect() {
    let (s, _) = run(App::Installer, installing(), vec![Event::InstallProgress(60), Event::Detached { id: ipad6().id }]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::Reconnect);
    let (s, e) = run(App::Installer, s, vec![Event::Attached { device: ipad6(), mode: UsbMode::Install }, Event::Reconnected { stream_incomplete: true }]);
    assert_eq!(e, vec![Effect::RestartStream]);
    assert!(matches!(s, State::Installing { percent: 0, link: Link::Up, .. }));
}

#[test]
fn done_quits() {
    let s = update(App::Installer, installing(), Event::InstallFinished { ok: true }).0;
    let (_, e) = update(App::Installer, s, Event::Continue);
    assert_eq!(e, vec![Effect::Quit]);
}

#[test]
fn only_waits_that_can_run_long_have_a_timeout() {
    assert!(crate::timeout(&splitting()).is_none());
    let waiting = State::WaitingForIpados { device: ipad6(), slow: false };
    assert!(crate::timeout(&waiting).is_some());
    let (slow, _) = update(App::Installer, waiting, Event::Timeout);
    assert!(crate::timeout(&slow).is_none(), "once slow, no second timeout");
}

#[test]
fn check_again_reads_the_storage_anew() {
    let (s, e) = update(App::Installer, choose_split(fresh()), Event::Retry);
    assert_eq!(e, vec![Effect::RefreshLayout]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::ChooseSplit);
}

#[test]
fn the_device_spins_while_the_install_system_starts_and_rests_once_ready() {
    let account = State::CreateAccount { device: ipad6(), account: Account::default(), env: None, erase_approved: false, slow: false };
    assert_eq!(view(App::Installer, &account).0.glyph, Glyph::Spinner);
    let ready = State::CreateAccount { device: ipad6(), account: Account::default(), env: Some(fresh()), erase_approved: false, slow: false };
    assert_eq!(view(App::Installer, &ready).0.glyph, Glyph::None);
}

#[test]
fn palera1n_boots_ipados_only_once_the_overlay_is_built() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))), "the overlay isn't built yet");
    assert!(fetches(&e).contains(&Asset::Overlay));
    let (flow, e) = step(App::Installer, flow, Event::AssetReady(Asset::Palera1n));
    assert!(!e.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))));
    let (flow, e) = step(App::Installer, flow, Event::AssetReady(Asset::Overlay));
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad6().id)]);
    assert!(flow.boot_waiting.is_none());
}

#[test]
fn no_split_starts_while_the_companion_reconnects() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue]);
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: fresh() });
    assert!(flow.companion);
    let (flow, _) = step(App::Installer, flow, Event::Approve(true));
    let (flow, _) = step(App::Installer, flow, Event::CompanionLost);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.is_empty() && matches!(flow.state, State::ChooseSplit { .. }), "held while disconnected");
    let (flow, _) = step(App::Installer, flow, Event::CompanionBack);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.iter().any(|e| matches!(e, Effect::StartSplit { .. })));
    assert!(matches!(flow.state, State::Splitting { .. }));
}

#[test]
fn the_splitting_screen_keeps_the_latest_progress() {
    let progress = SplitProgress { before_bytes: 128_000_000_000, target_bytes: 96_000_000_000, measured_bytes: 115_600_000_000, step_target_bytes: Some(113_500_000_000), step_from_bytes: None, confirmed_at: Some(100), started_at: Some(10), step_started_at: None };
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue]);
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: fresh() });
    // Not splitting yet: nothing to show it on.
    let (flow, e) = step(App::Installer, flow, Event::SplitProgress(progress));
    assert!(e.is_empty() && matches!(flow.state, State::ChooseSplit { .. }));
    let (flow, _) = step(App::Installer, flow, Event::Approve(true));
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Splitting { progress: None, .. }), "nothing measured before the companion says");
    let (flow, e) = step(App::Installer, flow, Event::SplitProgress(progress));
    assert!(e.is_empty());
    assert!(matches!(flow.state, State::Splitting { progress: Some(p), link: Link::Up, .. } if p == progress));
    let later = SplitProgress { measured_bytes: 113_500_000_000, step_target_bytes: Some(111_000_000_000), ..progress };
    let (flow, _) = step(App::Installer, flow, Event::SplitProgress(later));
    assert!(matches!(flow.state, State::Splitting { progress: Some(p), .. } if p == later));
    // The cable out and back in: the last numbers stay until new ones come.
    let (flow, _) = step(App::Installer, flow, Event::Detached { id: ipad6().id });
    assert!(matches!(flow.state, State::Splitting { link: Link::Lost, progress: Some(p), .. } if p == later));
    let (flow, _) = step(App::Installer, flow, Event::Attached { device: ipad6(), mode: UsbMode::Normal });
    assert!(matches!(flow.state, State::Splitting { link: Link::Up, progress: Some(p), .. } if p == later));
    let (flow, _) = step(App::Installer, flow, Event::SplitFinished { ok: true });
    assert!(matches!(flow.state, State::SplitDone { .. }));
}

#[test]
fn a_refused_split_keeps_its_reason_until_the_split_changes() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue]);
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: fresh() });
    let (flow, _) = step(App::Installer, flow, Event::Approve(true));
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Splitting { .. }));
    let (flow, _) = step(App::Installer, flow, Event::SplitRefused("too big".into()));
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: fresh() });
    assert!(matches!(flow.state, State::ChooseSplit { .. }));
    assert_eq!(flow.split_problem.as_deref(), Some("too big"));
    let (flow, _) = step(App::Installer, flow, Event::Approve(true));
    assert!(flow.split_problem.is_none());
}

fn with_install_system() -> Flow {
    steps(App::Installer, vec![Event::Started, Event::Attached { device: ipad6(), mode: UsbMode::Install }]).0
}

#[test]
fn an_install_system_found_at_start_continues_by_its_phase() {
    // Plan written, account staged: stream again from the start.
    let (flow, e) = step(App::Installer, with_install_system(), Event::Reconnected { stream_incomplete: true });
    assert!(matches!(flow.state, State::Installing { percent: 0, .. }));
    assert!(e.contains(&Effect::RestartStream));
    // Image in: it finishes by itself.
    let (flow, _) = step(App::Installer, with_install_system(), Event::Reconnected { stream_incomplete: false });
    let (flow, _) = step(App::Installer, flow, Event::Streamed);
    assert!(matches!(flow.state, State::Installing { streamed: true, .. }));
    // Done and failed.
    let (flow, e) = step(App::Installer, with_install_system(), Event::InstallFinished { ok: true });
    assert!(matches!(flow.state, State::Starting { .. }) && e.contains(&Effect::Notify("the system is installed.".into())));
    let (flow, _) = step(App::Installer, with_install_system(), Event::InstallRefused("disk".into()));
    assert!(matches!(flow.state, State::InstallFailed { .. }));
    assert_eq!(flow.install_problem.as_deref(), Some("disk"));
    // Nothing written yet: the account form, as after a boot.
    let (flow, _) = step(App::Installer, with_install_system(), Event::EnvReady { layout: installed_layout() });
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }));
}

#[test]
fn reopening_the_app_on_a_ready_install_system_prepares_into_free_space() {
    let free = Layout { total_gb: 128, ipados_gb: 64, ipados_used_gb: 20, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] };
    let (flow, e) = step(App::Installer, with_install_system(), Event::EnvReady { layout: free });
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }));
    // Preparing starts once the files it needs are in (they were started
    // when the device was found).
    assert!(flow.write_waiting && !e.contains(&Effect::PrepareInstall));
    let (flow, _) = step(App::Installer, flow, Event::EditAccount(account()));
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Installing { .. }));
    // Too little room: not prepared.
    let small = Layout { total_gb: 64, ipados_gb: 60, ipados_used_gb: 20, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] };
    let (flow, _) = step(App::Installer, with_install_system(), Event::EnvReady { layout: small });
    assert!(matches!(flow.state, State::NotPrepared { .. }));
}

#[test]
fn a_plan_without_the_account_asks_for_it_and_continues() {
    let (flow, _) = step(App::Installer, with_install_system(), Event::AccountNeeded);
    assert!(matches!(flow.state, State::CreateAccount { .. }) && flow.resuming);
    let (flow, _) = step(App::Installer, flow, Event::EditAccount(account()));
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Installing { .. }) && !flow.resuming);
    assert!(e.contains(&Effect::StartInstall(account())));
}

#[test]
fn an_install_system_that_fails_to_open_ends_the_wait_on_the_account_screen() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Skip, Event::ConfirmSkip]);
    let (flow, _) = step(App::Installer, flow, Event::InstallRefused("the install system has no receiver interface".into()));
    assert!(matches!(flow.state, State::InstallFailed { .. }));
    assert!(flow.install_problem.is_some());
}

#[test]
fn a_stalled_boot_shows_until_the_device_is_back_and_ends_with_the_screen() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue]);
    assert!(!flow.booting);
    let (flow, _) = step(App::Installer, flow, Event::BootStalled);
    assert!(flow.boot_stalled);
    let (flow, _) = step(App::Installer, flow, Event::BootResumed);
    assert!(!flow.boot_stalled);
    let (flow, _) = step(App::Installer, flow, Event::BootStalled);
    let (flow, _) = step(App::Installer, flow, Event::BootBooting);
    assert!(flow.booting && flow.boot_stalled);
    // Leaving the boot's screen ends both.
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: fresh() });
    assert!(!flow.booting && !flow.boot_stalled);
}

#[test]
fn ipados_that_never_answers_offers_to_start_over() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue]);
    assert_eq!(timeout(&flow.state), Some(std::time::Duration::from_secs(90)));
    let (flow, _) = step(App::Installer, flow, Event::Timeout);
    // Start over: the device as it is now.
    let (flow, _) = step(App::Installer, flow, Event::Retry);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }));
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    // The boot again (held until the overlay is built, as always).
    let booting = e.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))) || flow.boot_waiting.is_some();
    assert!(matches!(flow.state, State::WaitingForIpados { slow: false, .. }) && booting);
}

#[test]
fn a_split_that_erases_partitions_is_confirmed_in_a_dialog() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue]);
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: split_before() });
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(flow.confirming_split && e.is_empty(), "the dialog opens");
    let (flow, _) = step(App::Installer, flow, Event::Cancel);
    assert!(!flow.confirming_split && matches!(flow.state, State::ChooseSplit { approved: false, .. }));
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.is_empty(), "not approved yet");
    let (flow, _) = step(App::Installer, flow, Event::Approve(true));
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.iter().any(|e| matches!(e, Effect::StartSplit { .. })) && !flow.confirming_split);
}

// ---- Suggested split and resume ----

fn layout_of(total: u32, used: u32) -> Layout {
    Layout { total_gb: total, ipados_gb: total, ipados_used_gb: used, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }
}

#[test]
fn the_suggested_split_is_half_with_room_for_ipados_and_the_minimum_for_omarchy() {
    let space = crate::Space::default();
    assert_eq!(crate::suggested_size(&layout_of(128, 41), &space), 64, "50:50");
    assert_eq!(crate::suggested_size(&layout_of(128, 100), &space), 18, "iPadOS keeps 10 GB beyond what it uses");
    assert_eq!(crate::suggested_size(&layout_of(32, 15), &space), 10, "never below the minimum");
    assert_eq!(crate::suggested_size(&layout_of(128, 110), &space), 10, "the minimum, inside the hard limit");
    // A release that needs less: its minimum.
    assert_eq!(crate::suggested_size(&layout_of(32, 15), &crate::Space::of(Some(6_000_000_000), None)), 7);
}

/// A 16 GB iPad whose iPadOS can spare 8 GB, with Omarchy A's release.
fn sixteen_gb() -> Layout {
    Layout { total_gb: 16, ipados_gb: 16, ipados_used_gb: 6, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }
}

#[test]
fn a_release_states_the_space_it_needs() {
    // Nothing declared: 10 GB in all, and no recommendation beyond it.
    let none = crate::Space::default();
    assert_eq!((none.needed_bytes(), none.minimum_gb(), none.recommended_gb()), (10_000_000_000, 10, 10));
    assert!(!none.below_recommended(10));
    // Omarchy A: a 6 GB root and a 512 MiB boot partition are 6.54 GB, so 7;
    // 16 GB recommended.
    let omarchy = crate::Space::of(Some(6_000_000_000), Some(16_000_000_000));
    assert_eq!((omarchy.minimum_gb(), omarchy.recommended_gb()), (7, 16));
    assert!(omarchy.below_recommended(15) && !omarchy.below_recommended(16));
    // A recommendation below the minimum is the minimum.
    assert_eq!(crate::Space::of(Some(6_000_000_000), Some(1)).recommended_gb(), 7);
    assert_eq!(sixteen_gb().max_omarchy_gb(), 9);
}

#[test]
fn between_the_minimum_and_the_recommendation_the_split_goes_on() {
    let device = Device { id: DeviceId("e".into()), board: "j71b".into(), name: "iPad".into(), model: Model::IpadHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: false, a11: false, passcode: None, whole_device: false };
    let omarchy = crate::Space::of(Some(6_000_000_000), Some(16_000_000_000));
    let flow = Flow { state: State::WaitingForIpados { device: device.clone(), slow: false }, ..Flow::new() };
    // Before the release is read, 9 GB is no room.
    let (before, _) = step(App::Installer, flow.clone(), Event::IpadosReady { layout: sixteen_gb() });
    assert_eq!(crate::view::view_flow(App::Installer, &before).1, crate::view::ScreenKind::ChooseSplitNoRoom);
    let (flow, _) = step(App::Installer, flow, Event::Space(omarchy));
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: sixteen_gb() });
    assert_eq!(crate::view::view_flow(App::Installer, &flow).1, crate::view::ScreenKind::ChooseSplitLittleRoom);
    // It opens at the minimum: iPadOS keeps what it can.
    assert!(matches!(flow.state, State::ChooseSplit { omarchy_gb: 7, .. }));
    assert_eq!(flow.space_check(), Some(crate::SpaceCheck { chosen_gb: 7, minimum_gb: 7, recommended_gb: 16, below_recommended: true }));
    // Below the minimum it stays.
    let (small, _) = step(App::Installer, flow.clone(), Event::SetOmarchySize(6));
    let (small, _) = step(App::Installer, small, Event::Approve(true));
    let (small, effects) = step(App::Installer, small, Event::Continue);
    assert!(matches!(small.state, State::ChooseSplit { .. }) && effects.is_empty());
    // 7 GB, below the recommendation: the split starts.
    let (flow, _) = step(App::Installer, flow, Event::SetOmarchySize(7));
    let (flow, _) = step(App::Installer, flow, Event::Approve(true));
    let (flow, effects) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Splitting { omarchy_gb: 7, .. }));
    assert_eq!(effects, vec![Effect::StartSplit { omarchy_gb: 7 }]);
}

#[test]
fn a_relaunched_installer_picks_up_at_the_split() {
    // The iPad still runs this install's iPadOS: the companion answers.
    let s = update(App::Installer, State::start(), Event::Attached { device: ipad6(), mode: UsbMode::Normal }).0;
    let (s, e) = update(App::Installer, s, Event::IpadosReady { layout: layout_of(128, 41) });
    assert!(matches!(s, State::ChooseSplit { omarchy_gb: 64, approved: false, .. }));
    assert!(e.is_empty(), "no second boot");
}

#[test]
fn quitting_from_the_temporary_ipados_restarts_the_ipad_first() {
    let s = State::ChooseSplit { device: ipad6(), layout: layout_of(128, 41), omarchy_gb: 64, approved: false };
    let (_, e) = update(App::Installer, s, Event::Quit);
    assert_eq!(e, vec![Effect::RestartIpad, Effect::Quit]);
    let (_, e) = update(App::Installer, State::start(), Event::Quit);
    assert_eq!(e, vec![Effect::Quit], "nothing to restart before palera1n");
}

#[test]
fn dfu_on_the_split_screen_starts_from_found_again() {
    let s = State::ChooseSplit { device: ipad6(), layout: layout_of(128, 41), omarchy_gb: 64, approved: false };
    let (s, _) = update(App::Installer, s, dfu(ipad6()));
    assert!(matches!(s, State::Found { .. }));
}

#[test]
fn dfu_where_the_next_step_asks_for_it_takes_that_step() {
    let d = ipad6();
    let l = layout_of(128, 41);
    let go = |s: State| update(App::Installer, s, dfu(ipad6()));
    let (s, e) = go(State::SplitDone { device: d.clone(), omarchy_gb: 64 });
    assert!(matches!(s, State::CreateAccount { env: None, .. }) && e == vec![Effect::BootInstallEnv(d.id.clone())]);
    let (s, _) = go(State::InstallFailed { device: d.clone() });
    assert!(matches!(s, State::CreateAccount { env: None, .. }));
    let (s, e) = go(State::NotPrepared { device: d.clone(), env: None });
    assert!(matches!(s, State::WaitingForIpados { .. }) && e == vec![Effect::BootIpadosWithOverlay(d.id.clone())]);
    // The install system restarted into DFU: boot it again, keeping the account.
    let (s, e) = go(State::ConfirmErase { device: d.clone(), account: account(), layout: l.clone(), approved: true });
    assert!(matches!(&s, State::CreateAccount { env: None, account: a, .. } if *a == account()));
    assert_eq!(e, vec![Effect::BootInstallEnv(d.id.clone())]);
}

#[test]
fn the_installed_system_coming_up_finishes_an_install_whose_done_got_lost() {
    let d = ipad6();
    let s = State::Installing { device: d.clone(), percent: 100, link: Link::Up, streamed: true, step: None };
    let (s, _) = update(App::Installer, s, Event::Attached { device: d, mode: UsbMode::Installed });
    assert!(matches!(s, State::Starting { .. }));
}


#[test]
fn palera1n_2_pins_cover_every_supported_host() {
    for (os, arch) in [("macos", "aarch64"), ("macos", "x86_64"), ("linux", "aarch64"), ("linux", "x86_64")] {
        let pin = assets::palera1n_2_pin(os, arch).expect("pinned");
        assert_eq!(pin.package, assets::Package::Bare);
        assert_eq!(pin.sha256.len(), 64);
    }
    assert!(assets::PALERA1N_2_RELEASE.ends_with("v2.4"));
}

fn iphone() -> Other {
    Other { name: "iPhone".into(), mode: "ios".into(), held_by: None }
}

#[test]
fn another_device_holds_the_start_until_it_is_gone() {
    let app = App::Installer;
    let mut flow = Flow::new();
    // palera1n takes the first device it finds; iBSS, the default, would not wait.
    flow.options.start = Some(Start::Palera1n);
    flow.state = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, _) = step(app, flow, Event::Others(vec![Other { name: "iPad (6th generation)".into(), mode: "dfu".into(), held_by: None }, iphone()]));
    assert!(flow.refusing());
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Several);
    // The iPad arrives in DFU: the install system's start waits.
    let (flow, effects) = step(app, flow, dfu(ipad6()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{effects:?}");
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }));
    // The iPhone is unplugged: the start goes.
    let (flow, effects) = step(app, flow, Event::Others(Vec::new()));
    assert!(effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{effects:?}");
    assert!(!flow.refusing() && flow.held.is_empty());
}

#[test]
fn an_addressed_ibss_start_does_not_wait_for_other_devices() {
    let phone = n42();
    for (app, expected) in [
        (App::Installer, "install"),
        (App::Launcher, "entries"),
    ] {
        let mut flow = Flow::new();
        flow.options.start = Some(Start::Ibss);
        flow.state = State::DfuAgain {
            device: phone.clone(),
            why: Again::Install,
            seen: None,
            recovery: None,
            again: false,
            awaits_start: false,
            by_hand: false,
            started: false,
        };
        let (flow, _) = step(app, flow, Event::Others(vec![iphone(), iphone()]));
        let (_, effects) = step(app, flow, seen(phone.clone(), UsbMode::PwnedDfu));
        let started = effects.iter().any(|effect| match (expected, effect) {
            ("install", Effect::BootInstallEnv(id)) | ("entries", Effect::ListEntries(id)) => id == &phone.id,
            _ => false,
        });
        assert!(started, "{app:?}: {effects:?}");
    }
}

#[test]
fn a_held_start_is_dropped_when_the_flow_moves_on() {
    let app = App::Installer;
    let mut flow = Flow::new();
    flow.options.start = Some(Start::Palera1n);
    flow.state = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, _) = step(app, flow, Event::Others(vec![iphone(), iphone()]));
    let (flow, _) = step(app, flow, dfu(ipad6()));
    assert_eq!(flow.held.len(), 1);
    // The start failed meanwhile (palera1n saw the other device): back to DFU mode again.
    let (flow, _) = step(app, flow, Event::ChainFailed(String::from("another device is connected")));
    assert!(flow.held.is_empty(), "{:?}", flow.state);
    let (_, effects) = step(app, flow, Event::Others(Vec::new()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))));
}

#[test]
fn once_the_install_system_is_up_others_dont_stop_it() {
    let app = App::Installer;
    let mut flow = Flow::new();
    flow.state = State::CreateAccount { device: ipad6(), account: Account::default(), env: Some(fresh()), erase_approved: false, slow: false };
    let (flow, _) = step(app, flow, Event::Others(vec![iphone(), iphone()]));
    assert!(!flow.refusing());
}

#[test]
fn the_launcher_holds_its_start_too_and_lets_go_once_the_system_starts() {
    let app = App::Launcher;
    let mut palera1n = Flow::new();
    palera1n.options.start = Some(Start::Palera1n);
    let (flow, _) = step(app, palera1n, Event::Others(vec![iphone(), iphone()]));
    assert!(flow.refusing());
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Several);
    // The iPad in DFU: Start doesn't go through, also not afterwards by itself.
    let (flow, _) = step(app, flow, dfu(ipad6()));
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(effects.is_empty() && matches!(flow.state, State::Found { .. }), "{effects:?}");
    let (flow, effects) = step(app, flow, Event::Others(Vec::new()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::ListEntries(_))), "{effects:?}");
    // Starting again after a failure (no press) is held until they're gone.
    let mut again = flow.clone();
    again.state = State::DfuAgain { device: ipad6(), why: Again::Retry, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (again, _) = step(app, again, Event::Others(vec![iphone(), iphone()]));
    let (again, effects) = step(app, again, dfu(ipad6()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::ListEntries(_))), "{effects:?}");
    let (_, effects) = step(app, again, Event::Others(Vec::new()));
    assert!(effects.iter().any(|e| matches!(e, Effect::ListEntries(_))), "{effects:?}");
    // Start; then choosing waits as well.
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(effects.iter().any(|e| matches!(e, Effect::ListEntries(_))), "{effects:?}");
    let entries = vec![
        Entry { id: "a".into(), title: "A".into(), kernel: "6.1".into(), default: true },
        Entry { id: "b".into(), title: "B".into(), kernel: "6.1".into(), default: false },
    ];
    let (flow, _) = step(app, flow, Event::EntriesListed(entries));
    let (flow, _) = step(app, flow, Event::Others(vec![iphone(), iphone()]));
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(effects.is_empty() && matches!(flow.state, State::ChooseEntry { .. }));
    let (flow, _) = step(app, flow, Event::Others(Vec::new()));
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(matches!(effects[..], [Effect::BootEntry(_)]), "{effects:?}");
    // Starting: the launcher is done with the device.
    let (flow, _) = step(app, flow, Event::Others(vec![iphone(), iphone()]));
    assert!(!flow.refusing());
}

#[test]
fn the_launchers_failed_start_is_the_installers() {
    let app = App::Launcher;
    let (flow, _) = step(app, Flow::new(), dfu(ipad6()));
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(matches!(effects[..], [Effect::ListEntries(_)]), "{effects:?}");
    let (flow, _) = step(app, flow, Event::StartAttempt(2));
    let (flow, _) = step(app, flow, Event::ChainFailed("palera1n: Unable to perform checkm8".into()));
    // DFU mode again, with palera1n's reason, as in the installer (3.1r).
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }), "{:?}", flow.state);
    assert_eq!(flow.start_problem.as_deref(), Some("palera1n: Unable to perform checkm8"));
    // Seen in DFU mode again, nothing starts by itself (it may be the
    // same DFU session); Start: the launcher's route again (m1n1, the systems).
    let (flow, effects) = step(app, flow, dfu(ipad6()));
    assert!(matches!(flow.state, State::DfuAgain { .. }) && effects.is_empty(), "{effects:?}");
    let (flow, effects) = step(app, flow, Event::Continue);
    assert!(matches!(flow.state, State::Launching { .. }) && matches!(effects[..], [Effect::ListEntries(_)]), "{effects:?}");
    // m1n1 failing to start the entry goes the same way.
    let mut flow = flow;
    flow.state = State::Starting { device: ipad6(), title: "A".into() };
    let (flow, _) = step(app, flow, Event::ChainFailed("m1n1 is not running".into()));
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }));
}

#[test]
fn a_device_whose_work_is_over_is_free_for_other_work() {
    let device = ipad6();
    for over in [
        State::Starting { device: device.clone(), title: "System".into() },
        State::InstallFailed { device: device.clone() },
        State::NothingInstalled { device: device.clone() },
        State::Unsupported { device: device.clone(), not_for: None },
    ] {
        assert!(over.device().is_some() && over.working().is_none(), "{over:?}");
    }
    let found = State::Found { device: device.clone(), mode: UsbMode::Dfu, confirm_skip: false, restart: false };
    assert_eq!(found.working(), Some(&device));
    assert!(State::start().working().is_none());
}

#[test]
fn a_device_other_work_holds_is_waited_for_not_unplugged() {
    let held = |by: &str| Other { name: "iPad".into(), mode: "dfu".into(), held_by: Some(by.into()) };
    let with = |others: Vec<Other>| step(App::Launcher, Flow::new(), Event::Others(others)).0;
    let flow = with(vec![held("orchard load")]);
    assert!(flow.refusing());
    let said = flow.in_use().unwrap();
    assert_eq!(said.title, "This device is in use");
    assert_eq!(said.hint, "orchard load is working on it. This goes on when it has finished.");
    // Who holds it is not always known.
    assert!(with(vec![held("")]).in_use().unwrap().hint.starts_with("Another Orchard program is working on it."));
    assert_eq!(with(vec![held("a"), held("b")]).in_use().unwrap().title, "These devices are in use");
    // With a device that nobody holds beside it, it is "more than one device".
    assert_eq!(with(vec![held("orchard load"), iphone()]).in_use(), None);
    assert_eq!(with(vec![]).in_use(), None);
}

#[test]
fn space_that_is_there_is_measured_in_bytes_against_orchards_least() {
    let layout = |bytes: u64| Layout { total_gb: 64, ipados_gb: 54, ipados_used_gb: 20, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: bytes, stays: vec![] };
    // 9.5 GB reads as 10 GB and is less than the 10 GB a release that declares nothing needs.
    let space = crate::Space::default();
    assert_eq!(layout(0).outside_gb(), 10);
    assert!(!layout(9_500_000_000).has_room(&space));
    assert!(layout(space.needed_bytes()).has_room(&space));
    assert!(!layout(space.needed_bytes() - 1).has_room(&space));
    // A release that needs 6 GB and a boot partition: 9.5 GB holds it.
    assert!(layout(9_500_000_000).has_room(&crate::Space::of(Some(6_000_000_000), None)));
    // Where only whole GB are known, they decide.
    assert!(layout(0).has_room(&space));
    let small = Layout { total_gb: 64, ipados_gb: 55, ipados_used_gb: 20, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    assert!(!small.has_room(&space));
}

fn recovery(device: Device) -> Event {
    Event::Attached { device, mode: UsbMode::Recovery }
}

fn phase(s: &State) -> Option<recovery::Phase> {
    s.recovery().map(|r| r.phase.clone())
}

// ---- From recovery mode into DFU mode (rows 5 and 10) ----

/// A round for the split, the device in recovery mode: the run, at Start.
fn run_ready() -> State {
    run(App::Installer, State::start(), vec![recovery(ipad6()), Event::Continue]).0
}

#[test]
fn the_guided_run_from_recovery_mode_into_dfu_mode() {
    use recovery::Phase;
    let app = App::Installer;
    let s = run_ready();
    assert_eq!(phase(&s), Some(Phase::ready()));
    assert_eq!(crate::timer(&s), None);
    // Start: the device is told to start normally if the run is given up.
    let (s, e) = update(app, s, Event::Continue);
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad6().id)]);
    assert_eq!(phase(&s), Some(Phase::GetReady));
    assert_eq!(crate::timer(&s), Some(("recovery-get-ready", recovery::GET_READY)));
    let (s, e) = update(app, s, Event::Timeout);
    assert!(e.is_empty());
    assert_eq!((phase(&s), crate::timer(&s).map(|t| t.0)), (Some(Phase::Hold), Some("recovery-hold")));
    // The restart goes out at the end of the hold.
    let (s, e) = update(app, s, Event::Timeout);
    assert_eq!(e, vec![Effect::RestartFromRecovery(ipad6().id)]);
    assert_eq!(phase(&s), Some(Phase::Restarted));
    // Off USB: expected; the run stays.
    let (s, _) = update(app, s, Event::Detached { id: ipad6().id });
    assert_eq!(phase(&s), Some(Phase::Restarted));
    let (s, _) = update(app, s, Event::Timeout);
    assert_eq!((phase(&s), crate::timer(&s).map(|t| t.0)), (Some(Phase::LetGo), Some("recovery-let-go")));
    assert_eq!(kind(app, &s), ScreenKind::DfuAgain);
    // DFU mode: the helper is started.
    let (s, e) = update(app, s, dfu(ipad6()));
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad6().id)]);
    assert_eq!(kind(app, &s), ScreenKind::WaitingForIpados);
}

/// The run of the iPad 6 just after its restart.
fn restarted() -> State {
    let s = run(App::Installer, run_ready(), vec![Event::Continue, Event::Timeout, Event::Timeout, Event::Detached { id: ipad6().id }]).0;
    assert_eq!(phase(&s), Some(recovery::Phase::Restarted));
    s
}

#[test]
fn a_run_that_comes_back_in_recovery_mode_offers_it_again() {
    let (s, _) = update(App::Installer, restarted(), Event::Timeout);
    let (s, e) = update(App::Installer, s, recovery(ipad6()));
    assert!(e.is_empty());
    assert_eq!(phase(&s), Some(recovery::Phase::Ready { again: true, problem: None }));
    // And again from Start.
    let (s, e) = update(App::Installer, s, Event::Continue);
    assert_eq!((phase(&s), e), (Some(recovery::Phase::GetReady), vec![Effect::PrepareRecovery(ipad6().id)]));
}

#[test]
fn a_run_that_starts_ipados_instead_is_sent_into_recovery_again() {
    let app = App::Installer;
    // No buttons held any more: the device came back in iOS.
    let waiting = run(app, restarted(), vec![Event::Timeout, Event::Timeout]).0;
    assert_eq!(phase(&waiting), Some(recovery::Phase::Waiting));
    let (s, e) = update(app, waiting, seen(ipad6(), UsbMode::Normal));
    assert!(e.is_empty() && matches!(s, State::DfuAgain { awaits_start: true, .. }), "it waits for Start: {e:?}");
    // At once: no run is left that says it is still restarting.
    assert!(matches!(s, State::DfuAgain { recovery: None, again: true, .. }) && crate::timer(&s).is_none(), "{s:?}");
    let (s, e) = update(app, s, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad6().id)]);
    // In recovery mode because Start sent it there: a new run, at its steps,
    // and the device starts normally again if this one is given up too.
    let (s, e) = update(app, s, recovery(ipad6()));
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad6().id)]);
    assert_eq!(phase(&s), Some(recovery::Phase::ready()));
    // The same after the run had ended.
    let ended = run(app, restarted(), vec![Event::Timeout, Event::Timeout, Event::Timeout]).0;
    assert_eq!(phase(&ended), None);
    let s = run(app, ended, vec![seen(ipad6(), UsbMode::Normal), recovery(ipad6())]).0;
    assert_eq!(phase(&s), Some(recovery::Phase::Ready { again: true, problem: None }));
}

#[test]
fn a_run_that_shows_nothing_for_long_ends() {
    // Home is held for LET_GO only; then no buttons while the installer waits.
    let s = run(App::Installer, restarted(), vec![Event::Timeout, Event::Timeout]).0;
    assert_eq!(phase(&s), Some(recovery::Phase::Waiting));
    assert_eq!(crate::timer(&s), Some(("recovery-waiting", recovery::WAITING)));
    assert_eq!(recovery::LET_GO, std::time::Duration::from_secs(12));
    // Back in recovery while waiting: the steps again.
    let (back, _) = update(App::Installer, s.clone(), recovery(ipad6()));
    assert_eq!(phase(&back), Some(recovery::Phase::Ready { again: true, problem: None }));
    // Late DFU mode still counts.
    assert_eq!(kind(App::Installer, &update(App::Installer, s.clone(), dfu(ipad6())).0), ScreenKind::WaitingForIpados);
    let (s, _) = update(App::Installer, s, Event::Timeout);
    assert_eq!(phase(&s), None);
    assert!(matches!(s, State::DfuAgain { .. }), "the round stays, whatever the device does next");
}

#[test]
fn stop_goes_back_to_start_until_the_restart_went_out() {
    let app = App::Installer;
    let get_ready = update(app, run_ready(), Event::Continue).0;
    assert_eq!(phase(&update(app, get_ready.clone(), Event::Cancel).0), Some(recovery::Phase::ready()));
    let hold = update(app, get_ready, Event::Timeout).0;
    let (stopped, e) = update(app, hold, Event::Cancel);
    assert!(e.is_empty(), "no restart after Stop");
    assert_eq!(phase(&stopped), Some(recovery::Phase::ready()));
    // After the restart there is no Stop.
    assert_eq!(phase(&update(app, restarted(), Event::Cancel).0), Some(recovery::Phase::Restarted));
}

#[test]
fn unplugged_before_the_restart_the_run_is_over() {
    let app = App::Installer;
    let hold = run(app, run_ready(), vec![Event::Continue, Event::Timeout]).0;
    let (s, e) = update(app, hold, Event::Detached { id: ipad6().id });
    assert!(e.is_empty(), "no restart for a device that is gone");
    assert_eq!(phase(&s), None);
}

#[test]
fn a_command_that_fails_shows_why_and_offers_start_again() {
    let app = App::Installer;
    let get_ready = run(app, run_ready(), vec![Event::Continue]).0;
    let (s, _) = update(app, get_ready, Event::RecoveryFailed("the device did not answer".into()));
    assert_eq!(phase(&s), Some(recovery::Phase::Ready { again: false, problem: Some("the device did not answer".into()) }));
}

#[test]
fn another_device_before_the_restart_goes_back_to_start() {
    let app = App::Installer;
    let mut flow = Flow::new();
    for event in [recovery(ipad6()), Event::Continue, Event::Continue, Event::Timeout] {
        flow = step(app, flow, event).0;
    }
    assert_eq!(phase(&flow.state), Some(recovery::Phase::Hold));
    let (flow, _) = step(app, flow, Event::Others(vec![iphone(), iphone()]));
    assert_eq!(phase(&flow.state), Some(recovery::Phase::ready()));
    // Start doesn't go through while it is there.
    let (flow, e) = step(app, flow, Event::Continue);
    assert!(e.is_empty() && phase(&flow.state) == Some(recovery::Phase::ready()));
}

#[test]
fn the_second_round_ends_in_the_install_from_dfu_or_pwned_dfu() {
    let app = App::Installer;
    let again = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (s, _) = update(app, again.clone(), recovery(ipad6()));
    assert_eq!(phase(&s), Some(recovery::Phase::ready()));
    assert_eq!(kind(app, &s), ScreenKind::DfuAgain);
    let s = run(app, s, vec![Event::Continue, Event::Timeout, Event::Timeout, Event::Detached { id: ipad6().id }, Event::Timeout]).0;
    assert_eq!(phase(&s), Some(recovery::Phase::LetGo));
    let (s, e) = update(app, s, dfu(ipad6()));
    assert!(matches!(s, State::CreateAccount { env: None, .. }));
    assert_eq!(e, vec![Effect::BootInstallEnv(ipad6().id)]);
    // Pwned DFU mode ends this round too, but never the one for the split.
    assert_eq!(update(app, again, seen(ipad6(), UsbMode::PwnedDfu)).1, vec![Effect::BootInstallEnv(ipad6().id)]);
    let split = State::DfuAgain { device: ipad6(), why: Again::Prepare, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (s, e) = update(app, split, seen(ipad6(), UsbMode::PwnedDfu));
    assert!(e.is_empty() && matches!(s, State::DfuAgain { .. }));
}

#[test]
fn the_launcher_gets_the_same_entry_and_run() {
    let app = App::Launcher;
    let ipad = on(ipad6(), "16.5");
    let (s, e) = run(app, State::start(), vec![seen(ipad.clone(), UsbMode::Normal), Event::Continue]);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad.id.clone())]);
    let s = run(app, s, vec![recovery(ipad6()), Event::Continue, Event::Timeout, Event::Timeout, Event::Detached { id: ipad.id.clone() }, Event::Timeout]).0;
    assert_eq!(phase(&s), Some(recovery::Phase::LetGo));
    let (s, e) = update(app, s, dfu(ipad6()));
    assert_eq!(e, vec![Effect::ListEntries(ipad.id)]);
    assert_eq!(kind(app, &s), ScreenKind::Launching);
    // A device only a board gets into: the launcher waits for pwned DFU mode.
    let (s, e) = run(app, State::start(), vec![seen(on(xr(), "18.3.2"), UsbMode::Normal), Event::Continue]);
    assert!(e.is_empty() && matches!(s, State::WaitPwned { restarting: false, .. }));
    assert_eq!(update(app, s, seen(xr(), UsbMode::PwnedDfu)).1, vec![Effect::ListEntries(xr().id)]);
}

#[test]
fn the_buttons_follow_the_layout() {
    assert_eq!(recovery::buttons(Sequence::HomePower), ("Home", "Power"));
    assert_eq!(recovery::buttons(Sequence::VolumeDownSide), ("Volume Down", "Power"));
    assert_eq!(recovery::buttons(Sequence::VolumeSequence), ("Volume Down", "Power"));
}

#[test]
fn stopping_in_dfu_starts_nothing_there() {
    // `orchard dfu enter`: the launcher's way into DFU mode, ending there.
    let options = Options { stop_in_dfu: true, ..Default::default() };
    let (flow, effects) = steps(App::Launcher, vec![Event::SetOptions(options), dfu(ipad6()), Event::Continue]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", flow.state);
    assert!(!effects.iter().any(|e| matches!(e, Effect::ListEntries(_) | Effect::BootEntry(_))), "{effects:?}");
    // Without it the launcher goes on to start what's installed.
    let (flow, _) = steps(App::Launcher, vec![dfu(ipad6()), Event::Continue]);
    assert!(matches!(flow.state, State::Launching { .. }), "{:?}", flow.state);
}

// ---- iPadOS 12-14: a system snapshot holds space ----

fn snapshot_layout(removable: bool) -> Layout {
    Layout {
        total_gb: 32,
        ipados_gb: 32,
        ipados_used_gb: 13,
        ipados_floor_gb: 32,
        exact: None,
        snapshot: Some(HeldSnapshot { name: "com.apple.os.update-AB".into(), frees_gb: Some(18), removable, runs_from: !removable, reason: None }),
        outside: vec![],
        goes: None, outside_bytes: 0,
        stays: vec![],
    }
}

#[test]
fn a_held_floor_limits_the_split_not_the_used_space() {
    let l = snapshot_layout(true);
    assert_eq!((l.ipados_kept_gb(), l.max_omarchy_gb()), (32, 0));
    // The suggestion leaves iPadOS what it keeps, not only what it uses.
    let roomy = Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 20, ipados_floor_gb: 60, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    assert!(matches!(choose_split(roomy), State::ChooseSplit { omarchy_gb: 58, .. }), "128 - 60 - 10");
    assert_eq!(kind(App::Installer, &choose_split(snapshot_layout(true))), ScreenKind::ChooseSplitNoRoom);
}

#[test]
fn removing_a_snapshot_asks_the_companion_once_then_takes_its_layout() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: snapshot_layout(true) }]);
    let (flow, e) = step(App::Installer, flow, Event::RemoveSnapshot);
    assert_eq!(e, vec![Effect::RemoveSnapshot { name: "com.apple.os.update-AB".into() }]);
    assert!(flow.removing_snapshot);
    let (flow, e) = step(App::Installer, flow, Event::RemoveSnapshot);
    assert!(e.is_empty(), "once at a time");
    let freed = Layout { ipados_floor_gb: 13, snapshot: None, ..snapshot_layout(true) };
    let (flow, _) = step(App::Installer, flow, Event::IpadosReady { layout: freed });
    assert!(!flow.removing_snapshot);
    assert!(matches!(flow.state, State::ChooseSplit { omarchy_gb: 10, .. }), "iPadOS keeps its 13 GB and 10 more; the system at least 10");
    assert_eq!(kind(App::Installer, &flow.state), ScreenKind::ChooseSplitLittleRoom);
}

#[test]
fn a_refused_removal_says_why_in_the_box_and_a_running_snapshot_is_not_removed_directly() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: snapshot_layout(true) }]);
    let (flow, _) = step(App::Installer, flow, Event::RemoveSnapshot);
    let (flow, e) = step(App::Installer, flow, Event::SnapshotRefused("Storage changed.".into()));
    assert!(e.is_empty());
    assert!(!flow.removing_snapshot && !flow.snapshot_approved);
    assert_eq!(flow.snapshot_problem.as_deref(), Some("Storage changed."));
    assert_eq!(flow.split_problem, None, "the split itself didn't fail");
    // iPadOS runs from it: only the restart removes it.
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: snapshot_layout(false) }]);
    let (flow, e) = step(App::Installer, flow, Event::RemoveSnapshot);
    assert!(e.is_empty() && !flow.removing_snapshot);
    // Not on another screen.
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    assert!(step(App::Installer, flow, Event::RemoveSnapshot).1.is_empty());
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6())]);
    assert!(step(App::Installer, flow, Event::RestartSnapshot).1.is_empty());
}

#[test]
fn the_offer_does_not_depend_on_the_room() {
    // Room enough as it is: the snapshot is still offered.
    let roomy = Layout { total_gb: 64, ipados_gb: 64, ipados_used_gb: 20, ipados_floor_gb: 39, exact: None, snapshot: Some(HeldSnapshot { name: "u".into(), frees_gb: Some(19), removable: true, runs_from: false, reason: None }), outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    assert_eq!(roomy.max_omarchy_gb(), 24);
    assert_eq!(roomy.snapshot_offer().map(|(_, o)| o), Some(SnapshotOffer::Remove));
    let (title, body) = snapshot_confirm(SnapshotOffer::Remove);
    assert_eq!(title, "Remove system snapshot?");
    // No promise about the space: APFS measures it once the snapshot is gone.
    // (The device word follows the device: other tests change it.)
    assert!(body.ends_with(" then starts without it. It can't be brought back."), "{body}");
    assert!(!body.contains("GB"), "{body}");
    assert_eq!(snapshot_title(&roomy), "A system snapshot holds at least 19 GB");
    assert_eq!(snapshot_layout(false).snapshot_offer().map(|(_, o)| o), Some(SnapshotOffer::RestartAndRemove));
    // Neither removable nor run from: still shown, with the engine's reason.
    let kept = Layout {
        snapshot: Some(HeldSnapshot { removable: false, runs_from: false, reason: Some("Its metadata could not be read: no report.".into()), ..snapshot_layout(true).snapshot.unwrap() }),
        ..snapshot_layout(true)
    };
    assert_eq!(kept.snapshot_offer().map(|(_, o)| o), Some(SnapshotOffer::Kept));
    assert!(!kept.offers_snapshot_removal());
    assert_eq!(snapshot_body(&kept, SnapshotOffer::Kept), "Its metadata could not be read: no report.");
    // Without the engine's count, no number.
    let uncounted = Layout { snapshot: Some(HeldSnapshot { frees_gb: None, ..snapshot_layout(true).snapshot.unwrap() }), ..snapshot_layout(true) };
    assert_eq!(snapshot_title(&uncounted), "A system snapshot holds space");
    let (_, b) = snapshot_failure(&uncounted, SnapshotOffer::Remove, "Storage changed.");
    assert_eq!(b, "Storage changed.");
}

#[test]
fn restart_and_remove_renames_restarts_and_removes_after_the_next_start_without_asking_again() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: snapshot_layout(false) }]);
    let (flow, e) = step(App::Installer, flow, Event::AskRestartSnapshot(true));
    assert!(e.is_empty() && flow.confirming_restart);
    let (flow, e) = step(App::Installer, flow, Event::RestartSnapshot);
    assert_eq!(e, vec![Effect::RenameSnapshot { name: "com.apple.os.update-AB".into() }]);
    assert!(flow.renaming_snapshot && flow.snapshot_approved && !flow.confirming_restart);
    assert!(step(App::Installer, flow.clone(), Event::RestartSnapshot).1.is_empty(), "once at a time");
    // Renamed: the round into DFU mode for the split, the approval kept.
    let (flow, e) = step(App::Installer, flow, Event::SnapshotRenamed);
    assert!(e.is_empty());
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Prepare, .. }));
    assert!(flow.snapshot_approved && !flow.renaming_snapshot);
    // The iPad restarts into normal iPadOS: the round's Start sends it into
    // recovery mode, nothing before.
    let id = ipad6().id;
    let (flow, _) = step(App::Installer, flow, Event::Detached { id: id.clone() });
    let (flow, e) = step(App::Installer, flow, Event::Attached { device: ipad6(), mode: UsbMode::Normal });
    assert!(e.is_empty() && matches!(flow.state, State::DfuAgain { awaits_start: true, .. }), "{e:?}");
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(id.clone())]);
    assert!(flow.snapshot_approved);
    // DFU mode reached: the temporary iPadOS starts again.
    let (flow, _) = step(App::Installer, flow, dfu(ipad6()));
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    assert!(flow.snapshot_approved);
    let _ = id;
    // The renamed snapshot (checkra1n's orig-fs name) now may go: it goes.
    let renamed = Layout { snapshot: Some(HeldSnapshot { name: "orig-fs".into(), removable: true, runs_from: false, ..snapshot_layout(false).snapshot.unwrap() }), ..snapshot_layout(false) };
    let (flow, e) = step(App::Installer, flow, Event::IpadosReady { layout: renamed });
    assert_eq!(e, vec![Effect::RemoveSnapshot { name: "orig-fs".into() }]);
    assert!(flow.removing_snapshot);
    // Its answer: the approval is used up; the split has room.
    let freed = Layout { ipados_floor_gb: 13, snapshot: None, ..snapshot_layout(true) };
    let (flow, e) = step(App::Installer, flow, Event::IpadosReady { layout: freed });
    assert!(e.is_empty() && !flow.removing_snapshot && !flow.snapshot_approved);
    assert!(matches!(flow.state, State::ChooseSplit { .. }));
}

#[test]
fn the_approval_goes_on_a_refusal_start_over_and_when_it_still_runs_from_it() {
    let at_split = || steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: snapshot_layout(false) }]).0;
    let (flow, _) = step(App::Installer, at_split(), Event::RestartSnapshot);
    let (flow, _) = step(App::Installer, flow, Event::SnapshotRefused("iOS runs from another snapshot.".into()));
    assert!(!flow.snapshot_approved && !flow.renaming_snapshot);
    assert_eq!(flow.snapshot_problem.as_deref(), Some("iOS runs from another snapshot."));
    assert!(matches!(flow.state, State::ChooseSplit { .. }), "nothing restarted");
    // After the restart it still runs from it: nothing is removed, the offer shows again.
    let (flow, _) = step(App::Installer, at_split(), Event::RestartSnapshot);
    let (flow, _) = step(App::Installer, flow, Event::SnapshotRenamed);
    let (flow, _) = step(App::Installer, flow, dfu(ipad6()));
    let (flow, e) = step(App::Installer, flow, Event::IpadosReady { layout: snapshot_layout(false) });
    assert!(e.is_empty() && !flow.snapshot_approved && !flow.removing_snapshot);
    // Leaving the split's way drops it: a device that turns up elsewhere.
    let (flow, _) = step(App::Installer, at_split(), Event::RestartSnapshot);
    let (flow, _) = step(App::Installer, flow, Event::SnapshotRenamed);
    assert!(flow.snapshot_approved);
    let (flow, _) = step(App::Installer, flow, Event::Detached { id: ipad6().id });
    let (mut flow, _) = (flow, ());
    flow.state = State::start();
    let (flow, _) = step(App::Installer, flow, dfu(ipad6()));
    assert!(matches!(flow.state, State::Found { .. }), "{:?}", flow.state);
    assert!(!flow.snapshot_approved, "Start over drops it");
}

#[test]
fn no_room_says_what_holds_the_space_where_no_box_does() {
    let roomless = Layout { ipados_used_gb: 25, ..layout_of(32, 25) };
    assert!(no_room_hint(&roomless).unwrap().starts_with("Delete some apps"));
    // APFS keeps more than iPadOS uses but no snapshot is reported: nothing
    // is guessed, and nothing points to the command line.
    let held = Layout { ipados_floor_gb: 31, ..layout_of(32, 13) };
    let hint = no_room_hint(&held).unwrap();
    assert!(hint.starts_with("Delete some apps") && !hint.contains("orchard resize"), "{hint}");
    // A snapshot that can go: its box says it all.
    assert!(no_room_hint(&snapshot_layout(true)).is_none());
    assert!(no_room_hint(&snapshot_layout(false)).is_none());
    let (title, body) = snapshot_confirm(SnapshotOffer::RestartAndRemove);
    assert_eq!(title, "Restart and remove the snapshot?");
    assert!(body.contains(" restarts without the snapshot, and the installer walks you through starting it again. Then it removes the snapshot. It can't be brought back."), "{body}");
    let (t, b) = snapshot_failure(&snapshot_layout(true), SnapshotOffer::Remove, "The system volume could not be made writable.");
    assert!(t.ends_with(" didn't remove the snapshot"), "{t}");
    assert_eq!(b, "The system volume could not be made writable. The snapshot still holds 18 GB.");
    // No raw snapshot names and no Cydia in what the user reads.
    for text in [&snapshot_body(&snapshot_layout(true), SnapshotOffer::Remove), &snapshot_body(&snapshot_layout(false), SnapshotOffer::RestartAndRemove), &body, &snapshot_title(&snapshot_layout(true))] {
        assert!(!text.contains("com.apple") && !text.contains("Cydia"), "{text}");
    }
}

#[test]
fn the_window_asks_before_removing() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: snapshot_layout(true) }]);
    let (flow, e) = step(App::Installer, flow, Event::AskRemoveSnapshot(true));
    assert!(e.is_empty() && flow.confirming_snapshot);
    let (flow, _) = step(App::Installer, flow, Event::AskRemoveSnapshot(false));
    assert!(!flow.confirming_snapshot);
    let (flow, _) = step(App::Installer, flow, Event::AskRemoveSnapshot(true));
    let (flow, e) = step(App::Installer, flow, Event::RemoveSnapshot);
    assert_eq!(e.len(), 1);
    assert!(!flow.confirming_snapshot && flow.removing_snapshot);
}

#[test]
fn dfu_enter_restarts_orchard_linux_into_recovery_mode() {
    let app = App::Launcher;
    let ipad = ipad6();
    let mut flow = Flow::new();
    flow.options = Options { stop_in_dfu: true, ..Options::default() };
    let (flow, _) = step(app, flow, seen(ipad.clone(), UsbMode::Installed));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(ipad.id.clone())]);
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), .. }), "{:?}", flow.state);
    // Where that didn't work, the round says why (the steps show then).
    let (failed, _) = step(app, flow.clone(), Event::RecoveryFailed("sudo on the device asks for a password".into()));
    assert!(failed.enter_problem.is_some());
    // It restarted: off USB, then in recovery mode, where auto-boot goes
    // back on before anything else and the guided run takes over.
    let (flow, _) = step(app, flow, Event::Detached { id: ipad.id.clone() });
    let (flow, e) = step(app, flow, recovery(ipad6()));
    assert!(e.contains(&Effect::PrepareRecovery(ipad.id.clone())), "{e:?}");
    assert!(flow.state.recovery().is_some());
}

#[test]
fn dfu_enter_restarts_linux_on_a_board_that_needs_pwned_dfu_too() {
    // An A12 phone a user's board puts in pwned DFU mode: `orchard dfu
    // enter` still restarts its Linux into recovery mode instead of waiting
    // for pwned DFU mode with nothing on screen.
    let app = App::Launcher;
    let phone = xr();
    assert!(phone.routes.needs_pwned());
    let mut flow = Flow::new();
    flow.options = Options { stop_in_dfu: true, ..Options::default() };
    let (flow, _) = step(app, flow, seen(phone.clone(), UsbMode::Installed));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(phone.id.clone())]);
    assert!(!matches!(flow.state, State::WaitPwned { .. }), "{:?}", flow.state);
}

#[test]
fn a_launch_of_another_entry_restarts_orchard_linux_into_recovery_mode() {
    // `orchard launch --entry`: straight into recovery mode, as `orchard dfu
    // enter` does, never a round through iOS.
    let app = App::Launcher;
    let ipad = ipad6();
    let mut flow = Flow::new();
    flow.options = Options { restart_linux: true, ..Options::default() };
    let (flow, _) = step(app, flow, seen(ipad.clone(), UsbMode::Installed));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(ipad.id.clone())]);
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), .. }), "{:?}", flow.state);
    // Back in recovery mode the guided run goes on, as from iOS.
    let (restarted, _) = step(app, flow.clone(), Event::Detached { id: ipad.id.clone() });
    let (restarted, e) = step(app, restarted, recovery(ipad6()));
    assert!(e.contains(&Effect::PrepareRecovery(ipad.id.clone())), "{e:?}");
    assert!(restarted.state.recovery().is_some());
}

#[test]
fn a_launch_whose_restart_into_recovery_fails_waits_for_the_buttons() {
    // SSH, sudo, the NVRAM write or the device refused: the run doesn't
    // end. It says why, the button steps show, and it goes on as soon as
    // the same device turns up in recovery or DFU mode, whoever put it there.
    let app = App::Launcher;
    let ipad = ipad6();
    let mut flow = Flow::new();
    flow.options = Options { restart_linux: true, ..Options::default() };
    let (flow, _) = step(app, flow, seen(ipad.clone(), UsbMode::Installed));
    let (flow, _) = step(app, flow, Event::Continue);
    let (failed, e) = step(app, flow, Event::RecoveryFailed("ssh: connection refused".into()));
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(failed.enter_problem.as_deref(), Some("ssh: connection refused"));
    assert!(matches!(failed.state, State::DfuAgain { .. }), "{:?}", failed.state);
    // Put in DFU mode by the buttons: the launch goes on.
    let (gone, _) = step(app, failed.clone(), Event::Detached { id: ipad.id.clone() });
    let (in_dfu, _) = step(app, gone.clone(), dfu(ipad6()));
    assert!(matches!(in_dfu.state, State::Launching { .. }), "{:?}", in_dfu.state);
    // Or in recovery mode: the guided run takes over.
    let (in_recovery, _) = step(app, gone, recovery(ipad6()));
    assert!(in_recovery.state.recovery().is_some(), "{:?}", in_recovery.state);
}

#[test]
fn a_launch_restarts_linux_into_recovery_on_a_board_that_needs_pwned_dfu_too() {
    // The user's board takes it from recovery mode as from iOS; where the
    // restart fails, the wait for pwned DFU mode goes on.
    let app = App::Launcher;
    let phone = xr();
    let mut flow = Flow::new();
    flow.options = Options { restart_linux: true, ..Options::default() };
    let (flow, _) = step(app, flow, seen(phone.clone(), UsbMode::Installed));
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(phone.id.clone())]);
    assert!(matches!(flow.state, State::WaitPwned { .. }), "{:?}", flow.state);
    let (flow, _) = step(app, flow, Event::RecoveryFailed("the device refused".into()));
    assert!(matches!(flow.state, State::WaitPwned { .. }), "{:?}", flow.state);
}

#[test]
fn without_dfu_enter_orchard_linux_is_left_running() {
    let app = App::Launcher;
    let (flow, _) = step(app, Flow::new(), seen(ipad6(), UsbMode::Installed));
    let (flow, e) = step(app, flow, Event::Continue);
    assert!(e.is_empty());
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Installed, .. }));
}

// ---- The one app: Install or Start, Choose a system ----

fn offer(channel: Channel, orchard: Orchard) -> Offer {
    Offer::new(channel, orchard)
}

fn systems() -> Vec<System> {
    vec![
        System { id: "omarchy-a".into(), name: "Omarchy A".into(), channels: vec![offer(Channel::Stable, Orchard::Dev), offer(Channel::Dev, Orchard::Dev)], formerly: Vec::new(), unavailable: Default::default() },
        System { id: "minimal-linux".into(), name: "Minimal Alpine".into(), channels: vec![offer(Channel::Stable, Orchard::Dev)], formerly: Vec::new(), unavailable: Default::default() },
    ]
}

/// The window's flow: one app, the list read, `events` after.
fn one_app(events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut flow = Flow { one_app: true, ..Flow::new() };
    let mut effects = Vec::new();
    for event in [Event::Started, Event::Systems(systems())].into_iter().chain(events) {
        let (next, mut e) = step(App::Installer, flow, event);
        flow = next;
        effects.append(&mut e);
    }
    (flow, effects)
}

#[test]
fn the_one_app_reads_the_list_and_fetches_nothing_of_a_system_before_one_is_chosen() {
    let (flow, e) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(e.contains(&Effect::FetchSystems));
    let fetched = fetches(&e);
    for asset in assets::FROM_SYSTEM {
        assert!(!fetched.contains(&asset), "{asset:?} before a system is chosen");
    }
    assert!(fetched.contains(&Asset::Chain), "what starts the device needs no system");
    let (device, kind) = view_flow(App::Installer, &flow);
    assert_eq!(kind, ScreenKind::InstallOrStart);
    assert_eq!(device.glyph, Glyph::Check);
}

#[test]
fn install_chooses_a_system_then_makes_room_with_its_release() {
    let (flow, e) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::ChooseSystem);
    assert!(matches!(flow.state, State::ChooseSystem { selected: 0, channel: Channel::Stable, .. }));
    // The selected system's first channel is fetched ahead while the user decides.
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable })));
    for asset in assets::FROM_SYSTEM {
        assert!(fetches(&e).contains(&asset), "{asset:?} ahead of the choice");
    }
    // The switch fetches ahead what differs: the dev build's root. The
    // kernel package, still on its way, again: the runtime stopped the stable
    // channel's downloads. Continue takes what was fetched ahead.
    let (flow, e) = step(App::Installer, flow, Event::SetChannel(Channel::Dev));
    assert_eq!(e.first(), Some(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Dev })));
    assert_eq!(fetches(&e), [Asset::RootImage, Asset::KernelPackage]);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(fetches(&e).is_empty());
    assert_eq!(flow.system, Some(Chosen { id: "omarchy-a".into(), channel: Channel::Dev }));
    // Found as the installer's: making room comes next, the device lit
    // without the check (that confirmed Found only).
    let (device, kind) = view_flow(App::Installer, &flow);
    assert_eq!(kind, ScreenKind::Found);
    assert_eq!(device.glyph, Glyph::None);
    assert_eq!(device.screen, Screen::Lit);
    assert_eq!(flow.app, Some(App::Installer));
    assert_eq!(rules::found(flow.app_for(App::Installer), &flow.options, flow.state.device().unwrap(), UsbMode::Normal, false).next, rules::Next::RoomAfterRestart);
}

/// Another channel while the kernel package downloads: the runtime stops
/// that download with the channel's, so it is fetched again; the account
/// step waited for it for good ("Still downloading Omarchy A.", Discord,
/// 2026-12-15). One already in is kept: both channels share it.
#[test]
fn another_channel_fetches_a_kernel_package_still_on_its_way_again() {
    let (flow, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    assert_eq!(*flow.assets.get(Asset::KernelPackage), AssetState::Fetching);
    let (_, e) = step(App::Installer, flow, Event::SetChannel(Channel::Dev));
    assert_eq!(fetches(&e), [Asset::RootImage, Asset::KernelPackage]);

    let (flow, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install, Event::AssetReady(Asset::KernelPackage)]);
    let (flow, e) = step(App::Installer, flow, Event::SetChannel(Channel::Dev));
    assert_eq!(fetches(&e), [Asset::RootImage]);
    assert_eq!(*flow.assets.get(Asset::KernelPackage), AssetState::Ready);
}

/// Omarchy A lists edge first: "Choose a system" fetches edge ahead. When
/// edge's newest build can't be read, the error doesn't cover the list:
/// Stable can still be chosen, and is fetched with its own release, and
/// Continue goes on with it (tools#402).
#[test]
fn a_failed_prefetch_of_the_first_channel_leaves_the_other_one_to_choose() {
    let edge_first = vec![System {
        id: "omarchy-a".into(),
        name: "Omarchy A".into(),
        channels: vec![offer(Channel::Dev, Orchard::Dev), offer(Channel::Stable, Orchard::Dev)],
        formerly: Vec::new(),
        unavailable: Default::default(),
    }];
    let mut flow = Flow { one_app: true, ..Flow::new() };
    let mut e = Vec::new();
    for event in [Event::Started, Event::Systems(edge_first), seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install] {
        let (next, mut more) = step(App::Installer, flow, event);
        flow = next;
        e.append(&mut more);
    }
    assert!(matches!(flow.state, State::ChooseSystem { channel: Channel::Dev, .. }));
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Dev })));
    // Edge's pointer is missing: its root and kernel package fail.
    let why = "https://github.com/OrchardLinux/omarchy-a/releases/download/dev/latest.json: not found";
    let (flow, _) = step(App::Installer, flow, Event::AssetFailed(Asset::RootImage, Cause::Other, why.into()));
    let (flow, _) = step(App::Installer, flow, Event::AssetFailed(Asset::KernelPackage, Cause::Other, why.into()));
    assert!(flow.assets.failed().is_some());
    assert_eq!(flow.failed_asset(), None, "no error over the list while the choice is open");
    // Stable: its release from now on, and what failed fetched again with it.
    let (flow, e) = step(App::Installer, flow, Event::SetChannel(Channel::Stable));
    assert_eq!(e.first(), Some(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable })));
    assert_eq!(fetches(&e), [Asset::RootImage, Asset::KernelPackage]);
    assert_eq!(flow.assets.failed(), None);
    // Continue takes it as it was fetched: nothing again, on to making room.
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(fetches(&e).is_empty());
    assert_eq!(flow.system, Some(Chosen { id: "omarchy-a".into(), channel: Channel::Stable }));
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::Found);
}

/// Continue with the choice whose fetch failed: the error shows then, and
/// Try again fetches it again.
#[test]
fn continue_with_a_failed_choice_shows_the_error() {
    let (flow, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    let (flow, _) = step(App::Installer, flow, Event::AssetFailed(Asset::RootImage, Cause::Network, "offline".into()));
    assert_eq!(flow.failed_asset(), None);
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert_eq!(flow.failed_asset(), Some((Asset::RootImage, Cause::Network, "offline")));
    let (_, e) = step(App::Installer, flow, Event::RetryAssets);
    assert_eq!(fetches(&e), [Asset::RootImage]);
}

#[test]
fn a_system_without_a_dev_channel_takes_stable_and_refuses_dev() {
    let (flow, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install, Event::SetChannel(Channel::Dev), Event::SelectSystem(1)]);
    assert!(matches!(flow.state, State::ChooseSystem { selected: 1, channel: Channel::Stable, .. }));
    let (flow, _) = step(App::Installer, flow, Event::SetChannel(Channel::Dev));
    assert!(matches!(flow.state, State::ChooseSystem { channel: Channel::Stable, .. }));
}

#[test]
fn a_link_with_a_former_id_finds_the_system_by_its_id() {
    let renamed = vec![System { id: "alpine".into(), formerly: vec!["minimal-linux".into()], ..systems().remove(1) }, systems().remove(0)];
    let mut flow = Flow { one_app: true, only_system: Some("minimal-linux".into()), ..Flow::new() };
    let mut effects = Vec::new();
    for event in [Event::Started, Event::Systems(renamed)] {
        let (next, mut e) = step(App::Installer, flow, event);
        flow = next;
        effects.append(&mut e);
    }
    // Its current id from then on.
    assert_eq!(flow.systems.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["alpine"]);
    assert!(effects.contains(&Effect::UseSystem(Chosen { id: "alpine".into(), channel: Channel::Stable })));
}

#[test]
fn a_links_found_continues_into_its_system_then_making_room() {
    let mut flow = Flow { one_app: true, only_system: Some("omarchy-a".into()), ..Flow::new() };
    let mut effects = Vec::new();
    for event in [Event::Started, Event::Systems(systems()), seen(on(ipad6(), "16.5"), UsbMode::Normal)] {
        let (next, mut e) = step(App::Installer, flow, event);
        flow = next;
        effects.append(&mut e);
    }
    // Its system is chosen as the list comes in: its files start at once.
    assert_eq!(flow.systems.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["omarchy-a"]);
    assert!(effects.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable })));
    assert!(fetches(&effects).contains(&Asset::RootImage));
    // Found: Continue alone (no Start a system), in DFU mode too.
    let (device, kind) = view_flow(App::Installer, &flow);
    assert_eq!(kind, ScreenKind::InstallOrStart);
    assert_eq!(device.glyph, Glyph::Check);
    let (same, e) = step(App::Installer, flow.clone(), Event::StartSystem);
    assert!(e.is_empty());
    assert_eq!(same.state, flow.state);
    // "Choose a system" with its system alone; the version can change.
    let (flow, _) = step(App::Installer, flow, Event::Install);
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::ChooseSystem);
    let (flow, e) = step(App::Installer, flow, Event::SetChannel(Channel::Dev));
    assert_eq!(e.first(), Some(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Dev })));
    assert_eq!(fetches(&e), [Asset::RootImage, Asset::KernelPackage], "the dev build's root anew, and the kernel package still on its way, whose download the channel stopped");
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    // Then making room.
    let (device, kind) = view_flow(App::Installer, &flow);
    assert_eq!(kind, ScreenKind::Found);
    assert_eq!(device.glyph, Glyph::None);
    let mut dfu_flow = Flow { one_app: true, only_system: Some("omarchy-a".into()), ..Flow::new() };
    for event in [Event::Started, Event::Systems(systems()), dfu(ipad6())] {
        dfu_flow = step(App::Installer, dfu_flow, event).0;
    }
    assert_eq!(view_flow(App::Installer, &dfu_flow).1, ScreenKind::InstallOrStart);
    // A link's channel from the command (--channel dev) is taken as the list comes in.
    let mut dev = Flow { one_app: true, only_system: Some("omarchy-a".into()), channel: Some(Channel::Dev), ..Flow::new() };
    for event in [Event::Started, Event::Systems(systems())] {
        dev = step(App::Installer, dev, event).0;
    }
    assert_eq!(dev.system, Some(Chosen { id: "omarchy-a".into(), channel: Channel::Dev }));
}

#[test]
fn start_a_system_takes_the_launchers_way_into_dfu_mode() {
    let (flow, e) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::StartSystem]);
    assert_eq!(flow.app, Some(App::Launcher));
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, .. }));
    assert!(e.contains(&Effect::EnterRecovery(ipad6().id)));
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(_))));
}

#[test]
fn a_device_found_in_dfu_mode_is_asked_to_start_or_install_a_new_system() {
    let (flow, _) = one_app(vec![dfu(ipad6())]);
    assert!(flow.asks_install_or_start());
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::InstallOrStart);
    // Start: what is installed, straight away (no round, no list first).
    let (started, e) = step(App::Installer, flow.clone(), Event::StartSystem);
    assert_eq!(started.app, Some(App::Launcher));
    assert!(matches!(started.state, State::Launching { .. }));
    assert_eq!(e, vec![Effect::ListEntries(ipad6().id)]);
    // Install a new system: "Choose a system", then making room from DFU
    // mode, where the split made before can be skipped.
    let (chose, _) = step(App::Installer, flow, Event::Install);
    assert_eq!(view_flow(App::Installer, &chose).1, ScreenKind::ChooseSystem);
    let (found, _) = step(App::Installer, chose, Event::Continue);
    assert!(matches!(found.state, State::Found { mode: UsbMode::Dfu, .. }));
    let view = rules::found(found.app_for(App::Installer), &found.options, &ipad6(), UsbMode::Dfu, false);
    assert_eq!(view.next, rules::Next::RoomFromDfu);
    assert!(view.can_skip);
    let (account, e) = steps_from(found, vec![Event::Skip, Event::ConfirmSkip]);
    assert!(matches!(account.state, State::CreateAccount { env: None, .. }));
    assert_eq!(e, vec![Effect::BootInstallEnv(ipad6().id)]);
    // Continue still starts what is installed (as before the question).
    let (flow, _) = one_app(vec![dfu(ipad6())]);
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Launching { .. }));
}

#[test]
fn a_device_that_only_starts_from_pwned_dfu_is_not_asked_in_plain_dfu_mode() {
    let (flow, _) = one_app(vec![dfu(xr())]);
    assert!(!flow.asks_install_or_start());
    let (flow, _) = one_app(vec![seen(xr(), UsbMode::PwnedDfu)]);
    assert!(flow.asks_install_or_start());
}

/// Reopened after a crash with the install system up (no system chosen in
/// this window yet): the install system's failure, Retry, the iPad put in
/// DFU mode. The start failed at once, over and over ("no system is chosen
/// to install"), and Start seemed to do nothing; now "Choose a system"
/// comes first.
#[test]
fn reopened_without_a_system_the_install_asks_for_one_instead_of_failing() {
    let (flow, _) = one_app(vec![seen(ipad6(), UsbMode::Install), Event::InstallRefused("The install system stopped.".into())]);
    assert!(matches!(flow.state, State::InstallFailed { .. }));
    let (flow, _) = step(App::Installer, flow, Event::Retry);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }));
    let (flow, e) = step(App::Installer, flow, dfu(ipad6()));
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{e:?}");
    assert!(matches!(flow.state, State::ChooseSystem { mode: UsbMode::Dfu, .. }));
    assert_eq!(flow.app, Some(App::Installer));
    // Chosen: Found as the installer's, in DFU mode, and the install from there.
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.iter().any(|e| matches!(e, Effect::UseSystem(_))) || flow.system.is_some());
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }));
    let (flow, e) = steps_from(flow, vec![Event::Skip, Event::ConfirmSkip]);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }));
    assert_eq!(e, vec![Effect::BootInstallEnv(ipad6().id)]);
}

/// Reported 2026-12-14 (iPhone 6, Linux Mint): the one app found the install
/// system already running, went to the account form with no system
/// chosen, and waited there for good ("Still downloading the system")
/// with nothing fetched. "Choose a system" comes first; the install
/// system's report is kept, and the account form follows the choice with
/// the system's files on their way.
#[test]
fn install_system_found_running_asks_for_a_system_before_the_account() {
    let (flow, e) = one_app(vec![seen(ipad6(), UsbMode::Install), Event::EnvReady { layout: installed_layout() }]);
    assert!(matches!(flow.state, State::ChooseSystem { mode: UsbMode::Install, .. }), "{:?}", flow.state);
    assert!(!e.contains(&Effect::PrepareInstall), "{e:?}");
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
    assert!(flow.system.is_some() && !flow.assets.held && flow.after_system.is_none());
    // The system's files are fetched; the install is prepared once they are in.
    assert!(e.contains(&Effect::PrepareInstall) || flow.write_waiting, "{e:?}");
    for asset in assets::FROM_SYSTEM {
        assert_ne!(*flow.assets.get(asset), AssetState::NotStarted, "{asset:?} never fetched");
    }
    // A link names its system: no question, the form once the list is in.
    let mut linked = Flow { one_app: true, only_system: Some("omarchy-a".into()), ..Flow::new() };
    for event in [Event::Started, seen(ipad6(), UsbMode::Install), Event::EnvReady { layout: installed_layout() }, Event::Systems(systems())] {
        linked = step(App::Installer, linked, event).0;
    }
    assert!(matches!(linked.state, State::CreateAccount { env: Some(_), .. }), "{:?}", linked.state);
    assert!(!linked.assets.held);
}

/// `events` on `flow`, in the window (the installer program).
fn steps_from(mut flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut effects = Vec::new();
    for event in events {
        let (next, mut e) = step(App::Installer, flow, event);
        flow = next;
        effects.append(&mut e);
    }
    (flow, effects)
}

#[test]
fn nothing_installed_offers_to_install_a_system() {
    let (flow, _) = one_app(vec![dfu(ipad6()), Event::StartSystem, Event::EntriesListed(vec![])]);
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::NothingInstalled);
    let (flow, _) = step(App::Installer, flow, Event::Install);
    assert_eq!(flow.app, Some(App::Installer));
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::ChooseSystem);
}

#[test]
fn the_terminal_and_the_old_programs_never_ask() {
    let (flow, e) = steps(App::Installer, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(!e.contains(&Effect::FetchSystems));
    assert!(fetches(&e).contains(&Asset::RootImage));
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::Found);
    let (flow, e) = step(App::Installer, flow, Event::Install);
    assert!(e.is_empty());
    assert!(matches!(flow.state, State::Found { .. }));
}

#[test]
fn a_greyed_choice_says_whether_the_model_the_version_or_pwned_dfu_is_why() {
    use rules::{helper_unavailable, start_unavailable, Unavailable};
    let ipad = on(ipad6(), "16.5");
    // checkra1n and Amethyst work on this model, not on iPadOS 16.5.
    assert_eq!(helper_unavailable(&ipad, Helper::Checkra1n), Some(Unavailable::Version));
    assert_eq!(helper_unavailable(&ipad, Helper::Amethyst), Some(Unavailable::Version));
    assert_eq!(helper_unavailable(&ipad, Helper::Palera1n), None);
    // Only Dopamine gets into an iPhone XR: palera1n is the model's limit.
    assert_eq!(helper_unavailable(&on(xr(), "17.0"), Helper::Palera1n), Some(Unavailable::Device));
    assert_eq!(start_unavailable(&xr(), Start::Palera1n, false), Some(Unavailable::Device));
    assert_eq!(start_unavailable(&ipad6(), Start::Palera1n, true), Some(Unavailable::PwnedDfu));
    assert_eq!(start_unavailable(&ipad6(), Start::Ibss, true), None);
}

#[test]
fn the_first_channel_is_the_default_and_a_channel_brings_its_orchard() {
    // A system whose stable follows orchard's releases and whose dev follows dev.
    let split = System { id: "split".into(), name: "Split".into(), channels: vec![offer(Channel::Dev, Orchard::Dev), offer(Channel::Stable, Orchard::Latest)], formerly: Vec::new(), unavailable: Default::default() };
    let mut flow = Flow { one_app: true, ..Flow::new() };
    for event in [Event::Started, Event::Systems(vec![split]), seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install] {
        flow = step(App::Installer, flow, event).0;
    }
    // Its first channel, dev, is the one it starts with.
    assert!(matches!(flow.state, State::ChooseSystem { channel: Channel::Dev, .. }));
    assert_eq!(flow.options.orchard, Orchard::Dev);
    // Stable brings orchard's releases: orchard's parts are fetched again for it.
    let (flow, e) = step(App::Installer, flow, Event::SetChannel(Channel::Stable));
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert_eq!(flow.options.orchard, Orchard::Latest);
    let fetched = fetches(&e);
    for asset in [Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::Chain, Asset::KernelPackage] {
        assert!(fetched.contains(&asset), "{asset:?} for orchard's releases");
    }
    // An orchard given on the command line stays.
    let mut pinned = Flow { one_app: true, orchard_pinned: true, ..Flow::new() };
    let split = System { id: "split".into(), name: "Split".into(), channels: vec![offer(Channel::Stable, Orchard::Latest)], formerly: Vec::new(), unavailable: Default::default() };
    for event in [Event::Started, Event::Systems(vec![split]), seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install, Event::Continue] {
        pinned = step(App::Installer, pinned, event).0;
    }
    assert_eq!(pinned.options.orchard, Orchard::Dev);
}

#[test]
fn selecting_another_system_fetches_its_first_channel_ahead() {
    let (flow, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    let (flow, e) = step(App::Installer, flow, Event::SelectSystem(1));
    assert_eq!(e.first(), Some(&Effect::UseSystem(Chosen { id: "minimal-linux".into(), channel: Channel::Stable })));
    assert!(fetches(&e).contains(&Asset::RootImage) && fetches(&e).contains(&Asset::KernelPackage));
    // Continue with it: nothing more to fetch.
    let (_, e) = step(App::Installer, flow, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(_))));
    assert!(fetches(&e).is_empty());
}

// ---- The Apple TV (5.15–5.22) ----

/// An Apple TV HD (J42d, 0x7000/0x34): Menu and Play/Pause on the remote.
fn apple_tv_hd() -> Device {
    Device { id: DeviceId("0x42D".into()), board: "j42d".into(), name: "Apple TV HD".into(), model: Model::AppleTvRemote, sequence: Sequence::MenuPlayPause, ..ipad6() }
}

/// An Apple TV 4K (1st generation) (J105a, 0x8011/0x02): the cable.
fn apple_tv_4k() -> Device {
    Device { id: DeviceId("0x105A".into()), board: "j105a".into(), name: "Apple TV 4K (1st generation)".into(), model: Model::AppleTvCable, sequence: Sequence::Cable, ..ipad6() }
}

#[test]
fn the_apple_tv_hd_holds_menu_and_play_pause_through_the_restart() {
    use recovery::Phase;
    let app = App::Installer;
    let tv = apple_tv_hd();
    let s = run(app, State::start(), vec![recovery(tv.clone()), Event::Continue]).0;
    assert_eq!(s.recovery().map(|r| r.row()), Some(None));
    let rows = recovery::rows(tv.sequence);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[2], (vec![recovery::Part::Text("Hold "), recovery::Part::Button("Menu"), recovery::Part::Text(" and "), recovery::Part::Button("Play/Pause")], Some("2 s")));
    assert_eq!(rows[3].1, Some("~8 s"));
    let (s, e) = update(app, s, Event::Continue);
    assert_eq!((phase(&s), e), (Some(Phase::GetReady), vec![Effect::PrepareRecovery(tv.id.clone())]));
    let (s, _) = update(app, s, Event::Timeout);
    // Hold: 2 s (palera1n's), Stop until then, step 3 lit.
    assert_eq!(crate::timer(&s), Some(("recovery-hold", recovery::HOLD)));
    assert!(s.recovery().unwrap().stoppable());
    assert_eq!(s.recovery().unwrap().row(), Some(2));
    // The restart at 2 s; both stay held about 8 s (step 4).
    let (s, e) = update(app, s, Event::Timeout);
    assert_eq!(e, vec![Effect::RestartFromRecovery(tv.id.clone())]);
    assert_eq!(phase(&s), Some(Phase::LetGo));
    assert_eq!(crate::timer(&s), Some(("recovery-let-go", recovery::KEEP_HOLDING)));
    let r = s.recovery().unwrap().clone();
    assert_eq!((r.row(), recovery::held(&r), r.stoppable()), (Some(3), (1., 1.), false));
    let (s, _) = update(app, s, Event::Detached { id: tv.id.clone() });
    let (s, e) = update(app, s, dfu(tv.clone()));
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(tv.id)]);
    assert_eq!(kind(app, &s), ScreenKind::WaitingForIpados);
}

#[test]
fn the_apple_tv_4k_restarts_into_dfu_mode_through_its_cable() {
    use recovery::Phase;
    let app = App::Installer;
    let tv = apple_tv_4k();
    let s = run(app, State::start(), vec![recovery(tv.clone()), Event::Continue]).0;
    assert_eq!(recovery::rows(tv.sequence).len(), 3);
    // Start: no countdown to get ready, no Stop, the cable step lit.
    let (s, e) = update(app, s, Event::Continue);
    assert_eq!((phase(&s), e), (Some(Phase::Hold), vec![Effect::PrepareRecovery(tv.id.clone())]));
    let r = s.recovery().unwrap().clone();
    assert_eq!((r.row(), r.stoppable(), recovery::countdown(&r, 0.5)), (Some(1), false, None));
    assert_eq!(phase(&update(app, s.clone(), Event::Cancel).0), Some(Phase::Hold));
    let (s, e) = update(app, s, Event::Timeout);
    assert_eq!(e, vec![Effect::RestartFromRecovery(tv.id.clone())]);
    assert_eq!(crate::timer(&s), Some(("recovery-restarted", recovery::CABLE_WAIT)));
    // Nothing for long: the installer waits for what comes back.
    let waiting = update(app, s.clone(), Event::Timeout).0;
    assert_eq!(phase(&waiting), Some(Phase::Waiting));
    let (s, e) = update(app, s, dfu(tv.clone()));
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(tv.id)]);
    assert_eq!(kind(app, &s), ScreenKind::WaitingForIpados);
}

#[test]
fn the_apple_tv_4k_takes_the_power_cord_where_tvos_cannot_be_reached() {
    let app = App::Installer;
    let tv = on(apple_tv_4k(), "17.0");
    let mut flow = Flow::new();
    for event in [seen(tv.clone(), UsbMode::Normal), Event::Continue, Event::RecoveryFailed("the device has not trusted this computer".into())] {
        flow = step(app, flow, event).0;
    }
    assert!(flow.power_cord);
    let (device, kind) = view_flow(app, &flow);
    assert_eq!(kind, ScreenKind::DfuAgain);
    assert!(device.cord && device.rings && device.glyph == Glyph::None);
    // Unplugged: still the power cord steps.
    let (flow, _) = step(app, flow, Event::Detached { id: tv.id.clone() });
    assert!(flow.power_cord && view_flow(app, &flow).0.cord);
    // Plugged back in, in DFU mode: on with the start, the steps gone.
    let (flow, _) = step(app, flow, dfu(apple_tv_4k()));
    assert!(!flow.power_cord && !view_flow(app, &flow).0.cord);
    // The Apple TV HD's way never is the power cord.
    let hd = on(apple_tv_hd(), "17.0");
    let mut flow = Flow::new();
    for event in [seen(hd, UsbMode::Normal), Event::Continue, Event::RecoveryFailed("no".into())] {
        flow = step(app, flow, event).0;
    }
    assert!(!flow.power_cord);
}

#[test]
fn an_apple_tv_drawing_has_no_screen_and_no_glyph() {
    let app = App::Installer;
    for tv in [apple_tv_hd(), apple_tv_4k()] {
        // Busy while it restarts into recovery mode (5.15, 5.19).
        let s = run(app, State::start(), vec![seen(on(tv.clone(), "17.0"), UsbMode::Normal), Event::Continue]).0;
        let (d, _) = view(app, &s);
        assert_eq!((d.glyph, d.screen, d.model), (Glyph::None, Screen::Off, tv.model));
        // Waiting for Start in recovery mode (5.16, 5.20): rings, its buttons.
        let s = run(app, State::start(), vec![recovery(tv.clone()), Event::Continue]).0;
        let (d, _) = view(app, &s);
        assert_eq!((d.rings, d.buttons, d.glyph), (true, Some(tv.sequence), Glyph::None));
        // An error tints it, still without a glyph.
        let (d, _) = view(app, &State::InstallFailed { device: tv.clone() });
        assert_eq!((d.tint, d.glyph), (Tint::Error, Glyph::None));
    }
}

// ---- kDFU from the device's own iOS (kloader) ----

/// An iPhone 5: A6, jailbroken iOS 8.4.1, kDFU entered from its own iOS;
/// only the iBSS route starts it and no helper works on it.
fn n42() -> Device {
    Device {
        id: DeviceId("0x1b2c3d4e5f".into()),
        board: "n42".into(),
        name: "iPhone 5 (Global)".into(),
        model: Model::IphoneHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Exact(Version(8, 4, 1)),
        routes: Routes { access: vec![], boot: vec![Start::Ibss], kdfu: true, from_dfu: false },
        arm: true,
        a11: false,
        passcode: None,
        whole_device: false,
    }
}

fn at_ios() -> Ctx {
    Ctx { at: Some(UsbMode::Normal), ..Ctx::default() }
}

fn entering(device: Device) -> State {
    State::EnteringKdfu { device, why: Again::Install, left: false, problem: None }
}

#[test]
fn a_kdfu_board_in_ios_is_installed_through_kdfu_without_a_board() {
    let phone = n42();
    let options = Options::default();
    assert!(rules::kdfu_from_ios(&options, &phone, UsbMode::Normal));
    assert!(!rules::kdfu_from_ios(&options, &phone, UsbMode::Recovery));
    assert!(!rules::kdfu_from_ios(&Options { kloader: false, ..Options::default() }, &phone, UsbMode::Normal));
    assert!(!rules::kdfu_from_ios(&options, &xr(), UsbMode::Normal), "a board without kdfu");
    let view = rules::found(App::Installer, &options, &phone, UsbMode::Normal, false);
    assert_eq!(view.next, rules::Next::Install);
    assert!(view.can_continue && !view.board_notice && !view.can_skip);
    // Found, Continue: into kDFU from iOS, with a key of ours or the given password.
    for app in [App::Installer, App::Launcher] {
        let (s, e) = run(app, State::start(), vec![seen(phone.clone(), UsbMode::Normal), Event::Continue]);
        assert_eq!(e, vec![Effect::EnterKdfu { id: phone.id.clone(), password: None }], "{app:?}");
        assert_eq!(s, entering(phone.clone()));
        assert_eq!(kind(app, &s), ScreenKind::EnteringKdfu);
        assert_eq!(crate::timer(&s), Some(("kdfu", KDFU_WAIT)));
    }
}

#[test]
fn into_dfu_mode_only_takes_a_kdfu_board_into_kdfu_from_ios() {
    // `orchard dfu enter`, `run` and `launch --disk` stop in DFU mode: a
    // jailbroken 32-bit board gets there through kDFU, as install and launch
    // take it, and nothing starts.
    let phone = n42();
    let options = Options { stop_in_dfu: true, ..Options::default() };
    let ctx = Ctx { options: options.clone(), at: Some(UsbMode::Normal), ..Ctx::default() };
    let (s, e) = update_with(App::Launcher, &ctx, State::Found { device: phone.clone(), mode: UsbMode::Normal, confirm_skip: false, restart: false }, Event::Continue);
    assert_eq!(e, vec![Effect::EnterKdfu { id: phone.id.clone(), password: None }]);
    assert_eq!(s, entering(phone.clone()));
    let ctx = Ctx { options: options.clone(), at: Some(UsbMode::PwnedDfu), ..Ctx::default() };
    let (s, e) = update_with(App::Launcher, &ctx, s, seen(phone.clone(), UsbMode::PwnedDfu));
    assert!(e.is_empty(), "{e:?}");
    assert!(matches!(s, State::Found { mode: UsbMode::Dfu, .. }), "{s:?}");
    // kloader off: left to the person, as before.
    let ctx = Ctx { options: Options { kloader: false, ..options }, at: Some(UsbMode::Normal), ..Ctx::default() };
    let (_, e) = update_with(App::Launcher, &ctx, State::Found { device: phone.clone(), mode: UsbMode::Normal, confirm_skip: false, restart: false }, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterKdfu { .. })), "{e:?}");
}

#[test]
fn kdfu_off_in_the_options_leaves_the_board_to_the_user() {
    let ctx = Ctx { options: Options { kloader: false, ..Options::default() }, at: Some(UsbMode::Normal), ..Ctx::default() };
    let (s, e) = update_with(App::Launcher, &ctx, State::Found { device: n42(), mode: UsbMode::Normal, confirm_skip: false, restart: false }, Event::Continue);
    assert!(e.is_empty() && matches!(s, State::WaitPwned { .. }), "{s:?}");
}

#[test]
fn kdfu_reached_goes_on_as_from_pwned_dfu() {
    let phone = n42();
    // kloader drops the phone off USB; DFU without a mark is kDFU (PwnedDfu).
    let s = run(App::Installer, entering(phone.clone()), vec![Event::KdfuLaunched, Event::Detached { id: phone.id.clone() }]).0;
    assert!(matches!(s, State::EnteringKdfu { left: true, problem: None, .. }));
    assert_eq!(view(App::Installer, &s).0.rings, true);
    let (s, e) = update(App::Installer, s, seen(phone.clone(), UsbMode::PwnedDfu));
    assert_eq!(e, vec![Effect::BootInstallEnv(phone.id.clone())]);
    assert_eq!(kind(App::Installer, &s), ScreenKind::CreateAccount);
    let (s, e) = update(App::Launcher, entering(phone.clone()), seen(phone.clone(), UsbMode::PwnedDfu));
    assert_eq!(e, vec![Effect::ListEntries(phone.id)]);
    assert_eq!(kind(App::Launcher, &s), ScreenKind::Launching);
}

#[test]
fn kdfu_asks_for_the_root_password_when_no_key_signs_in() {
    let phone = n42();
    let (s, e) = update(App::Installer, entering(phone.clone()), Event::KdfuNeedsPassword);
    assert!(e.is_empty());
    assert_eq!(s, State::KdfuPassword { device: phone.clone(), why: Again::Install, password: Secret::default(), problem: None });
    assert_eq!(kind(App::Installer, &s), ScreenKind::KdfuPassword);
    // Empty: nothing to send.
    let (s, e) = update_with(App::Installer, &at_ios(), s, Event::Continue);
    assert!(e.is_empty() && matches!(s, State::KdfuPassword { .. }));
    let (s, _) = update(App::Installer, s, Event::EditIosPassword("alpine".into()));
    let (s, e) = update_with(App::Installer, &at_ios(), s, Event::Continue);
    assert_eq!(e, vec![Effect::EnterKdfu { id: phone.id.clone(), password: Some("alpine".into()) }]);
    assert_eq!(s, entering(phone.clone()));
    // Refused: asked again, with why.
    let (s, _) = update(App::Installer, s, Event::KdfuRefused("iOS didn't take the password".into()));
    assert!(matches!(&s, State::KdfuPassword { password, problem: Some(p), .. } if password.is_empty() && p.contains("password")));
    // Off USB meanwhile: nothing is sent until it runs iOS again.
    let (s, e) = update_with(App::Installer, &Ctx::default(), State::KdfuPassword { device: phone.clone(), why: Again::Install, password: "x".into(), problem: None }, Event::Continue);
    assert!(e.is_empty() && matches!(s, State::KdfuPassword { .. }));
    let (s, _) = update_with(App::Installer, &at_ios(), s, Event::Cancel);
    assert!(matches!(s, State::Found { mode: UsbMode::Normal, .. }));
}

#[test]
fn kdfu_that_didnt_work_says_why_and_tries_again_from_ios() {
    let phone = n42();
    let (s, _) = update(App::Installer, entering(phone.clone()), Event::KdfuFailed("kloader exited: Killed: 9".into()));
    assert!(matches!(&s, State::EnteringKdfu { problem: Some(p), .. } if p.contains("Killed")));
    assert_eq!(kind(App::Installer, &s), ScreenKind::KdfuFailed);
    assert_eq!(crate::timer(&s), None, "no timeout over a shown problem");
    // Retry only with the phone in iOS.
    let (same, e) = update_with(App::Installer, &Ctx::default(), s.clone(), Event::Retry);
    assert!(e.is_empty() && same == s);
    let (s, e) = update_with(App::Installer, &at_ios(), s, Event::Retry);
    assert_eq!(e, vec![Effect::EnterKdfu { id: phone.id.clone(), password: None }]);
    assert_eq!(s, entering(phone.clone()));
    // Left iOS, then iOS again: kloader didn't get there.
    let s = run(App::Installer, s, vec![Event::Detached { id: phone.id.clone() }, seen(phone.clone(), UsbMode::Normal)]).0;
    assert!(matches!(&s, State::EnteringKdfu { left: false, problem: Some(p), .. } if p.contains("iOS again")), "{s:?}");
    // iOS seen before it ever left (the SSH session runs): no problem.
    let (s, _) = update(App::Installer, entering(phone.clone()), seen(phone.clone(), UsbMode::Normal));
    assert_eq!(s, entering(phone.clone()));
    // Ten minutes without kDFU.
    let (s, _) = update(App::Installer, entering(phone.clone()), Event::Timeout);
    assert!(matches!(&s, State::EnteringKdfu { problem: Some(p), .. } if p.contains("in time")));
}

#[test]
fn a_failed_install_from_ios_on_a_kdfu_board_goes_back_through_kdfu() {
    let phone = n42();
    let (s, e) = update_with(App::Installer, &at_ios(), State::InstallFailed { device: phone.clone() }, Event::Retry);
    assert_eq!(e, vec![Effect::EnterKdfu { id: phone.id.clone(), password: None }]);
    assert!(matches!(s, State::EnteringKdfu { why: Again::Retry, .. }));
}

#[test]
fn a_phone_known_only_by_its_udid_is_found_again_in_kdfu_by_its_board() {
    let by_udid = Device { id: DeviceId("udid-0123456789abcdef0123456789abcdef01234567".into()), ..n42() };
    let s = run(App::Installer, entering(by_udid.clone()), vec![Event::Detached { id: by_udid.id.clone() }]).0;
    let (s, e) = update(App::Installer, s, seen(n42(), UsbMode::PwnedDfu));
    assert_eq!(e, vec![Effect::BootInstallEnv(n42().id)], "DFU mode's ECID names it from now on");
    assert_eq!(s.device().map(|d| d.id.clone()), Some(n42().id));
    // Another board in kDFU is not it.
    let other = Device { id: DeviceId("0x99".into()), board: "p105".into(), ..n42() };
    let (s, e) = update(App::Installer, entering(by_udid), seen(other, UsbMode::PwnedDfu));
    assert!(e.is_empty() && matches!(s, State::EnteringKdfu { .. }));
}

#[test]
fn a_board_whose_default_is_ibss_starts_by_it_and_still_takes_palera1n_when_asked() {
    // routes.toml for the iPad 5 and the iPhone 7: palera1n and checkra1n
    // are taken there only when asked for, so they come after ibss.
    let ipad5 = Device { routes: Routes { boot: vec![Start::Ibss, Start::Palera1n, Start::Checkra1n], ..a10() }, ..ipad6() };
    assert!(!ipad5.routes.needs_pwned());
    assert_eq!(rules::start(&Options::default(), &ipad5, false), Some(Start::Ibss));
    let asked = Options { start: Some(Start::Palera1n), ..Options::default() };
    assert_eq!(rules::start(&asked, &ipad5, false), Some(Start::Palera1n));
}

// ---- DFU mode by hand where Continue restarts into recovery mode ----

#[test]
fn dfu_mode_by_hand_from_found_goes_on_from_there_with_what_ios_said() {
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let (flow, e) = steps(app, vec![seen(ipad.clone(), UsbMode::Normal), Event::Detached { id: ipad.id.clone() }]);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))) && matches!(flow.state, State::Connect), "off USB: Connect, nothing sent: {e:?} {:?}", flow.state);
    // DFU mode says no version: the one iOS told stays, and the round
    // starts at once, with no restart into recovery mode.
    let (flow, e) = step(app, flow, dfu(ipad6()));
    let boot = Effect::BootIpadosWithOverlay(ipad.id.clone());
    assert!(e.contains(&boot) || flow.boot_waiting == Some(boot), "{e:?}");
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))));
    assert!(matches!(&flow.state, State::WaitingForIpados { device, .. } if device.os == OsVersion::Exact(v("16.5"))), "{:?}", flow.state);
    assert!(flow.left_for_dfu.is_none());
}

#[test]
fn unplugged_and_back_in_ios_or_another_device_is_found_as_ever() {
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let gone = Event::Detached { id: ipad.id.clone() };
    let (flow, e) = steps(app, vec![seen(ipad.clone(), UsbMode::Normal), gone.clone(), seen(ipad.clone(), UsbMode::Normal)]);
    let acted = |e: &[Effect]| e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::BootIpadosWithOverlay(_) | Effect::BootInstallEnv(_)));
    assert!(!acted(&e) && matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }));
    let other = Device { id: DeviceId("0x9999".into()), ..ipad7() };
    let (flow, e) = steps(app, vec![seen(ipad.clone(), UsbMode::Normal), gone.clone(), dfu(other)]);
    assert!(!acted(&e) && matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }), "another device waits for Continue");
    // Found in DFU mode already: unplugged and back, it waits for Continue.
    let (flow, e) = steps(app, vec![dfu(ipad.clone()), gone, dfu(ipad)]);
    assert!(!acted(&e) && matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }));
}

#[test]
fn dfu_mode_by_hand_after_the_split_or_a_failed_install_installs() {
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    for state in [State::SplitDone { device: ipad.clone(), omarchy_gb: 32 }, State::InstallFailed { device: ipad.clone() }] {
        let (s, e) = run(app, state, vec![Event::Detached { id: ipad.id.clone() }, dfu(ipad6())]);
        assert_eq!(e, vec![Effect::BootInstallEnv(ipad.id.clone())]);
        assert!(matches!(s, State::CreateAccount { env: None, .. }));
    }
    let (s, e) = run(app, State::NotPrepared { device: ipad.clone(), env: None }, vec![Event::Detached { id: ipad.id.clone() }, dfu(ipad6())]);
    assert_eq!(e, vec![Effect::BootIpadosWithOverlay(ipad.id)]);
    assert!(matches!(s, State::WaitingForIpados { .. }));
}

#[test]
fn a_program_using_the_device_is_kept_until_it_lets_go() {
    let (flow, effects) = step(App::Installer, Flow::new(), Event::UsedBy(Some((4683, "Brave Browser".into()))));
    assert_eq!(flow.used_by, Some((4683, "Brave Browser".to_owned())));
    assert!(effects.is_empty());
    // Asking to quit it changes nothing by itself: the notice stays until it has let go.
    let (flow, _) = step(App::Installer, flow, Event::QuitUser);
    assert!(flow.used_by.is_some());
    let (flow, _) = step(App::Installer, flow, Event::UsedBy(None));
    assert_eq!(flow.used_by, None);
}

#[test]
fn usbmuxd_not_answering_is_said_until_it_answers() {
    let stopped = Usbmuxd { installed: true, command: Some("sudo systemctl restart usbmuxd".into()) };
    let (flow, effects) = step(App::Installer, Flow::new(), Event::Usbmuxd(Some(stopped.clone())));
    assert_eq!(flow.usbmuxd, Some(stopped.clone()));
    assert!(effects.is_empty());
    assert_eq!(stopped.text().0, "usbmuxd isn't running");
    assert!(stopped.text().1.ends_with("Run this in a terminal: sudo systemctl restart usbmuxd"));
    let missing = Usbmuxd { installed: false, command: None };
    assert_eq!(missing.text().0, "usbmuxd isn't installed");
    assert!(missing.text().1.ends_with("Install the usbmuxd package for this computer."));
    // The button: one start at a time; a failure says why; answering ends it.
    let (flow, effects) = step(App::Installer, flow, Event::FixUsbmuxd);
    assert_eq!(effects, vec![Effect::FixUsbmuxd]);
    assert_eq!(flow.usbmuxd_fix, Some(UsbmuxdFix::Running));
    let (flow, effects) = step(App::Installer, flow, Event::FixUsbmuxd);
    assert!(effects.is_empty(), "already running");
    let (flow, _) = step(App::Installer, flow, Event::UsbmuxdFixFailed("cancelled".into()));
    assert_eq!(flow.usbmuxd_fix, Some(UsbmuxdFix::Failed("cancelled".into())));
    let (flow, _) = step(App::Installer, flow, Event::Usbmuxd(None));
    assert_eq!(flow.usbmuxd, None);
    assert_eq!(flow.usbmuxd_fix, None);
    // Nothing to start: the button does nothing.
    let (_, effects) = step(App::Installer, flow, Event::FixUsbmuxd);
    assert!(effects.is_empty());
}

// ---- A system without a version for every board ----

/// Fedora as orchard's list has it: aarch64 only, with its reason.
fn fedora() -> System {
    System {
        id: "fedora".into(),
        name: "Fedora Remix".into(),
        channels: vec![offer(Channel::Stable, Orchard::Dev)],
        formerly: Vec::new(),
        unavailable: Unavailable { aarch64: None, armv7: Some(FEDORA_WHY.into()) },
    }
}

const FEDORA_WHY: &str = "Fedora has no 32-bit ARM version.";

#[test]
fn a_list_tags_a_system_by_the_architecture_it_has() {
    let fedora = fedora().unavailable;
    assert_eq!((fedora.tag(true), fedora.tag(false)), (Some("64-bit only"), None));
    let old = Unavailable { aarch64: Some("x".into()), armv7: None };
    assert_eq!((old.tag(false), old.tag(true)), (Some("32-bit only"), None));
    let none = Unavailable { aarch64: Some("x".into()), armv7: Some("y".into()) };
    assert_eq!(none.tag(true), Some("not available"));
    assert_eq!(Unavailable::default().tag(true), None);
}

fn run_flow(mut flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut effects = Vec::new();
    for event in events {
        let (next, mut e) = step(App::Installer, flow, event);
        flow = next;
        effects.append(&mut e);
    }
    (flow, effects)
}

#[test]
fn a_32_bit_device_cannot_choose_a_64_bit_only_system() {
    let list = vec![fedora(), systems().remove(1)];
    let flow = Flow { one_app: true, ..Flow::new() };
    let (flow, e) = run_flow(flow, vec![Event::Started, Event::Systems(list.clone()), seen(n42(), UsbMode::Normal), Event::Install]);
    // The list starts on the first one it can install, and fetches nothing of Fedora.
    assert!(matches!(flow.state, State::ChooseSystem { selected: 1, .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(c) if c.id == "fedora")));
    assert_eq!(flow.systems[0].unavailable_on(flow.state.device().unwrap()), Some(FEDORA_WHY));
    // Fedora's row can't be taken.
    let (flow, e) = step(App::Installer, flow, Event::SelectSystem(0));
    assert!(e.is_empty());
    assert!(matches!(flow.state, State::ChooseSystem { selected: 1, .. }));
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(c) if c.id == "fedora")));
    assert_eq!(flow.system.as_ref().map(|c| c.id.as_str()), Some("minimal-linux"));
    // A 64-bit device takes it as any other.
    let (flow, _) = run_flow(Flow { one_app: true, ..Flow::new() }, vec![Event::Started, Event::Systems(list), seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    assert!(matches!(flow.state, State::ChooseSystem { selected: 0, .. }));
    assert_eq!(flow.system.as_ref().map(|c| c.id.as_str()), Some("fedora"));
}

#[test]
fn a_named_64_bit_only_system_stops_on_a_32_bit_device_before_its_root_is_downloaded() {
    // A link (the one app) and the terminal (`orchard install fedora`) alike.
    let link = Flow { one_app: true, only_system: Some("fedora".into()), ..Flow::new() };
    let terminal = Flow { systems: vec![fedora()], ..Flow::new() };
    for (flow, first) in [(link, vec![Event::Started, Event::Systems(vec![fedora()])]), (terminal, vec![Event::Started])] {
        let (flow, e) = run_flow(flow, first);
        assert!(!fetches(&e).contains(&Asset::RootImage), "nothing before the board is known");
        let (stopped, e) = run_flow(flow.clone(), vec![seen(n42(), UsbMode::Normal)]);
        assert_eq!(stopped.state, State::Unsupported { device: n42(), not_for: Some(NotFor { system: "Fedora Remix".into(), why: FEDORA_WHY.into() }) });
        assert!(fetches(&e).is_empty(), "{e:?}");
        // On a 64-bit device its root comes once the board is known.
        let (_, e) = run_flow(flow, vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
        assert!(fetches(&e).contains(&Asset::RootImage));
    }
}

// ---- Use the whole iPad (8.1 to 8.21, T.16) ----

/// The 16 GB iPad of the design: iPadOS can't spare 10 GB.
fn too_small() -> Layout {
    Layout { total_gb: 16, ipados_gb: 16, ipados_used_gb: 14, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] }
}

#[test]
fn the_whole_ipad_is_offered_only_where_ibss_starts_without_ipados() {
    assert!(rules::whole_ipad(&ipad6()), "A7 to A11: iBSS from DFU mode");
    assert!(rules::whole_ipad(&xr()), "A12 and A13: the user's usbliter8 board takes it, as it does");
    assert!(!rules::whole_ipad(&Device { arm: true, ..ipad6() }), "32-bit: LwVM");
    let palera1n_only = Routes { boot: vec![Start::Palera1n, Start::Checkra1n], ..a10() };
    assert!(!rules::whole_ipad(&Device { routes: palera1n_only, ..ipad6() }));
    // On every split screen, room or not.
    for layout in [fresh(), split_before(), too_small()] {
        let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout }]);
        assert!(flow.whole_ipad_offered());
    }
}

#[test]
fn erasing_ipados_for_the_whole_ipad_needs_its_own_approval_then_installs_from_dfu_with_ibss() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: too_small() }]);
    let mut flow = flow;
    flow.at = Some((ipad6().id, UsbMode::Normal));
    let (flow, e) = step(App::Installer, flow, Event::AskWholeIpad(true));
    assert!(flow.confirming_whole && !flow.whole_approved && e.is_empty(), "8.21 opens");
    // Not approved: Erase iPadOS does nothing.
    let (flow, e) = step(App::Installer, flow, Event::UseWholeIpad);
    assert!(flow.confirming_whole && e.is_empty() && matches!(flow.state, State::ChooseSplit { .. }));
    // Cancel closes it, and the approval goes with it.
    let (flow, _) = step(App::Installer, flow, Event::ApproveWholeIpad(true));
    let (flow, _) = step(App::Installer, flow, Event::Cancel);
    assert!(!flow.confirming_whole && !flow.whole_approved && !flow.whole_ipad);
    let (flow, _) = step(App::Installer, flow, Event::AskWholeIpad(true));
    assert!(!flow.whole_approved, "asked again from the start");
    let (flow, _) = step(App::Installer, flow, Event::ApproveWholeIpad(true));
    let (flow, e) = step(App::Installer, flow, Event::UseWholeIpad);
    assert!(flow.whole_ipad && !flow.confirming_whole);
    assert_eq!(flow.options.start, None, "iPadOS still runs: the install starts as after a split");
    assert!(e.contains(&Effect::EnterRecovery(ipad6().id)), "no split: into recovery mode for the install");
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, .. }));
    assert!(!e.iter().any(|e| matches!(e, Effect::StartSplit { .. })));
}

/// Chosen in the install system, where the terminal's storage step asks: no
/// second round into DFU mode, and other events in between don't undo it.
#[test]
fn the_whole_ipad_can_be_chosen_in_the_install_system() {
    let full = Layout { outside: vec![], outside_bytes: 0, goes: None, ..too_small() };
    let account = Account { username: "me".into(), ..Default::default() };
    for state in [
        State::NotPrepared { device: ipad6(), env: Some(full.clone()) },
        State::CreateAccount { device: ipad6(), account: account.clone(), env: Some(full.clone()), erase_approved: false, slow: false },
    ] {
        let typed = matches!(state, State::CreateAccount { .. });
        let flow = Flow { state, ..Flow::new() };
        assert!(flow.whole_ipad_from_here() && !flow.whole_ipad_offered(), "not the split screens' own offer");
        let (flow, _) = step(App::Installer, flow, Event::UseWholeIpad);
        assert!(!flow.whole_ipad, "not without its approval");
        let (flow, _) = steps_from(flow, vec![Event::AskWholeIpad(true), Event::AssetReady(Asset::RootImage), Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
        assert!(flow.whole_ipad && !flow.confirming_whole);
        assert!(matches!(&flow.state, State::CreateAccount { env: None, account: kept, .. } if !typed || *kept == account));
        let all = Layout { ipados_gb: 0, ..full.clone() };
        let (flow, _) = step(App::Installer, flow, Event::EnvReady { layout: all });
        assert!(flow.whole_ipad && !flow.whole_ipad_from_here());
    }
    // Not where the board can't start without iPadOS, and not on a disk
    // that wasn't read.
    let state = |device: Device, layout: Layout| Flow { state: State::NotPrepared { device, env: Some(layout) }, ..Flow::new() };
    assert!(!state(Device { arm: true, ..ipad6() }, full.clone()).whole_ipad_from_here());
    assert!(!state(ipad6(), Layout { total_gb: 0, ipados_gb: 0, ..full }).whole_ipad_from_here());
}

#[test]
fn the_whole_ipad_lasts_through_the_round_into_dfu_and_not_beyond_the_run() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: too_small() }]);
    let mut flow = flow;
    flow.at = Some((ipad6().id, UsbMode::Normal));
    let (flow, _) = step(App::Installer, flow, Event::AskWholeIpad(true));
    let (flow, _) = step(App::Installer, flow, Event::ApproveWholeIpad(true));
    let (flow, _) = step(App::Installer, flow, Event::UseWholeIpad);
    assert!(flow.whole_ipad);
    // Still in iPadOS on its way into recovery mode, or unplugged and
    // back: the round into DFU mode goes on, and so does the choice.
    let (flow, _) = step(App::Installer, flow, seen(ipad6(), UsbMode::Normal));
    let (flow, _) = step(App::Installer, flow, Event::Detached { id: ipad6().id });
    let (flow, _) = step(App::Installer, flow, seen(ipad6(), UsbMode::Normal));
    assert!(flow.whole_ipad && matches!(flow.state, State::DfuAgain { why: Again::Install, .. }));
    // Unplugged from the Found screen: back at Connect, the choice is gone.
    let mut flow = flow;
    flow.state = State::Found { device: ipad6(), mode: UsbMode::Dfu, confirm_skip: false, restart: false };
    let (flow, _) = steps_from(flow, vec![Event::Detached { id: ipad6().id }]);
    assert!(matches!(flow.state, State::Connect) && !flow.whole_ipad);
}

#[test]
fn on_a12_the_whole_ipad_takes_the_usbliter8_path_from_ipados() {
    let ctx = Ctx { at: Some(UsbMode::Normal), ..Ctx::default() };
    let s = State::ChooseSplit { device: xr(), layout: too_small(), omarchy_gb: 0, approved: false };
    let mut flow = Flow::new();
    flow.state = s;
    flow.at = ctx.at.map(|m| (xr().id, m));
    let (flow, _) = steps_from(flow, vec![Event::AskWholeIpad(true), Event::ApproveWholeIpad(true)]);
    let (flow, e) = step(App::Installer, flow, Event::UseWholeIpad);
    assert!(flow.whole_ipad);
    assert!(matches!(flow.state, State::WaitPwned { why: Again::Install, .. }), "the board takes it from running iPadOS: {:?}", flow.state);
    assert!(e.contains(&Effect::RestartIpad), "as after \"Your iPad is ready\": a normal restart for the board");
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartFromRecovery(_) | Effect::PrepareRecovery(_))), "nothing restarts it: {e:?}");
    assert!(!matches!(flow.state, State::DfuAgain { .. }), "no guidance into DFU mode");
}

#[test]
fn an_install_that_erased_ipados_never_says_it_is_still_there() {
    let app = App::Installer;
    let installing = |whole_ipad: bool| {
        let state = State::Installing { device: xr(), percent: 40, link: Link::Up, streamed: false, step: None };
        Flow { state, whole_ipad, ..Flow::new() }
    };
    let failed = |whole_ipad: bool, event: Event| {
        let (flow, _) = step(app, installing(whole_ipad), event);
        assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
        flow.install_failed_text()
    };
    // In the words of the device on the cable, a global other tests change.
    let refused = || Event::InstallRefused("reads back differently".into());
    assert!(failed(false, refused()).ends_with(" and your data weren't touched."));
    assert!(failed(true, refused()).ends_with(" and your data may be erased already."));
    assert!(failed(true, Event::InstallRefusedUntouched("too small".into())).ends_with(" and your data weren't touched."));
    // The end still knows it, for what a restart does.
    let (flow, _) = step(app, installing(true), Event::InstallFinished { ok: true });
    assert!(flow.whole_ipad && matches!(flow.state, State::Starting { .. }), "{:?}", flow.state);
}

#[test]
fn the_launcher_starts_a_device_found_in_recovery_mode_with_ibss() {
    let launch = |device: Device, mode: UsbMode, options: Options| {
        let mut flow = Flow::new();
        flow.options = options;
        flow.state = State::Found { device: device.clone(), mode, confirm_skip: false, restart: false };
        flow.at = Some((device.id.clone(), mode));
        step(App::Launcher, flow, Event::Continue)
    };
    // Recovery mode, as a device without iPadOS comes up: the path after
    // "Your iPad is ready", into DFU mode, started with iBSS.
    let (flow, _) = launch(ipad6(), UsbMode::Recovery, Options::default());
    assert_eq!(flow.options.start, Some(Start::Ibss));
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, .. }), "{:?}", flow.state);
    // A start the user chose stays.
    let (flow, _) = launch(ipad6(), UsbMode::Recovery, Options { start: Some(Start::Checkra1n), ..Options::default() });
    assert_eq!(flow.options.start, Some(Start::Checkra1n));
    // From DFU mode, or in the installer: as before.
    let (flow, _) = launch(ipad6(), UsbMode::Dfu, Options::default());
    assert_eq!(flow.options.start, None);
    let mut flow = Flow::new();
    flow.state = State::Found { device: ipad6(), mode: UsbMode::Recovery, confirm_skip: false, restart: false };
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert_eq!(flow.options.start, None);
    // A12 and A13: their usbliter8 path, unchanged. The board takes the
    // device; the launcher neither restarts it nor guides it into DFU mode.
    let (flow, e) = launch(xr(), UsbMode::Recovery, Options::default());
    assert_eq!(flow.options.start, None);
    assert!(matches!(flow.state, State::WaitPwned { .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartFromRecovery(_) | Effect::PrepareRecovery(_))), "{e:?}");
}

#[test]
fn the_whole_ipad_is_not_offered_on_a_board_that_needs_its_own() {
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: too_small() }]);
    let mut flow = flow;
    if let State::ChooseSplit { device, .. } = &mut flow.state {
        device.routes.boot = vec![Start::Palera1n];
    }
    let (flow, _) = step(App::Installer, flow, Event::AskWholeIpad(true));
    assert!(!flow.confirming_whole);
}

/// Too little room outside iPadOS: the message gives the numbers and what
/// to do (linux#333); without a reported disk it is the split hint.
#[test]
fn no_room_says_how_much_is_needed_and_there() {
    let space = Space::of(Some(5_000_000_000), None);
    let env = Layout { total_gb: 64, ipados_gb: 60, goes: None, outside_bytes: 3_200_000_000, ..fresh() };
    let (title, what) = crate::no_room_text(Some(&env), &space, "Omarchy A", false);
    assert_eq!(title, "There isn't enough room outside iPadOS");
    assert!(what.starts_with("Omarchy A needs 5.5 GB outside iPadOS, and iPadOS's partitions leave 3.2 GB of the 64 GB."), "{what}");
    assert!(what.contains("leave it unpartitioned"), "{what}");
    let (title, _) = crate::no_room_text(None, &space, "Omarchy A", false);
    assert_eq!(title, "Your iPad's storage isn't split yet");
    // On LwVM free space doesn't stay: iOS takes it back into Data at its
    // next restart (linux#333), so the room is kept as one Linux partition.
    let (_, what) = crate::no_room_text(Some(&env), &space, "Omarchy A", true);
    assert!(what.contains("keep the room as one Linux partition") && what.contains("before iOS restarts"), "{what}");
    assert!(!what.contains("unpartitioned"), "{what}");
}

/// The ramdisk route: the default where the data puts it first, by name
/// only where the data says so; started without the overlay, and after the
/// split the device restarts into iOS for the round into DFU mode.
#[test]
fn the_ramdisk_route_is_the_default_where_the_data_puts_it_first_and_restarts_after_the_split() {
    let ramdisk = |named| Access { named, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] };
    let with = |named| {
        let mut d = ipad6();
        d.routes.access.insert(0, ramdisk(named));
        d
    };
    let with_route = || with(false);
    let ipad = with_route();
    // First in the data: the default on every version it takes, known or not.
    assert_eq!(rules::helper(&Options::default(), &ipad), Some(Helper::Ramdisk));
    for os in ["12.5.7", "14.8", "17.7.11"] {
        assert_eq!(rules::default_helper(&on(with_route(), os)), Some(Helper::Ramdisk), "{os}");
    }
    assert_eq!(rules::default_helper(&Device { os: OsVersion::Below15, ..with_route() }), Some(Helper::Ramdisk));
    // Below what it takes, the next that fits.
    assert_eq!(rules::default_helper(&on(with_route(), "11.4")), rules::default_helper(&on(ipad6(), "11.4")));
    // Marked as taken by name only (board data from before it was the
    // default): never the default, even where it is the only one.
    assert_eq!(rules::helper(&Options::default(), &with(true)), Some(Helper::Palera1n));
    assert_eq!(rules::default_helper(&Device { routes: Routes { access: vec![ramdisk(true)], ..ipad.routes.clone() }, ..ipad.clone() }), None);
    // Another route by name is taken in its place.
    assert_eq!(rules::helper(&Options { helper: Some(Helper::Palera1n), ..Options::default() }, &ipad), Some(Helper::Palera1n));
    let named = Options { helper: Some(Helper::Ramdisk), ..Options::default() };
    assert_eq!(rules::helper(&named, &with(true)), Some(Helper::Ramdisk));
    // A device whose data has no such route doesn't take it.
    assert_eq!(rules::helper_fit(&ipad6(), Helper::Ramdisk), rules::Fit::No);
    // The boot goes out at once: nothing waits for an overlay.
    let (flow, _) = steps(App::Installer, vec![Event::Started, Event::SetOptions(named.clone()), dfu(with_route())]);
    let (flow, effects) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    assert!(effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))), "{effects:?}");
    // After the split: a restart, then the round into DFU mode; nothing is
    // asked of an iOS that isn't running.
    let ctx = Ctx { options: named, at: Some(UsbMode::Normal), ..Ctx::default() };
    let (state, effects) = update_with(App::Installer, &ctx, State::SplitDone { device: with_route(), omarchy_gb: 32 }, Event::Continue);
    assert!(matches!(state, State::DfuAgain { why: Again::Install, .. }), "{state:?}");
    assert_eq!(effects, vec![Effect::RestartIpad]);
}

#[test]
fn nothing_restarts_a_device_into_recovery_mode_without_a_press() {
    // Every way into a round that nothing pressed begins, the device in
    // iOS: no restart into recovery mode until Start (Continue on the
    // round's screen); DFU mode by hand is taken meanwhile.
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let ios = Ctx { at: Some(UsbMode::Normal), ..Ctx::default() };
    let rounds: Vec<(App, State, Event)> = vec![
        (app, State::WaitingForIpados { device: ipad.clone(), slow: false }, Event::ChainFailed("it restarted".into())),
        (app, State::CreateAccount { device: ipad.clone(), account: Account::default(), env: None, erase_approved: false, slow: false }, Event::ChainFailed("it restarted".into())),
        (app, State::Splitting { device: ipad.clone(), omarchy_gb: 32, link: Link::Lost, reopened: false, progress: None }, Event::SplitFinished { ok: false }),
        (App::Launcher, State::Launching { device: ipad.clone() }, Event::ChainFailed("it restarted".into())),
        (App::Launcher, State::Starting { device: ipad.clone(), title: "Omarchy".into() }, Event::ChainFailed("it restarted".into())),
    ];
    for (app, state, event) in rounds {
        let (s, e) = update_with(app, &ios, state.clone(), event.clone());
        assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartLinuxIntoRecovery(_))), "{state:?} {event:?}: {e:?}");
        assert!(matches!(s, State::DfuAgain { seen: Some(UsbMode::Normal), awaits_start: true, by_hand: false, recovery: None, .. }), "{state:?}: {s:?}");
        let (gone, _) = update_with(app, &ios, s.clone(), Event::Detached { id: ipad.id.clone() });
        let (taken, _) = update(app, gone, dfu(ipad6()));
        assert!(matches!(taken, State::WaitingForIpados { .. } | State::CreateAccount { env: None, .. } | State::Launching { .. }), "{state:?}: {taken:?}");
        let (s, e) = update_with(app, &ios, s, Event::Continue);
        assert_eq!(e, vec![Effect::EnterRecovery(ipad.id.clone())], "{state:?}");
        assert!(matches!(s, State::DfuAgain { awaits_start: false, .. }));
    }
    // Off USB nothing waits for Start; back in iOS it does again.
    let s = State::DfuAgain { device: ipad.clone(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (s, e) = update(app, s, seen(ipad.clone(), UsbMode::Normal));
    assert!(e.is_empty() && matches!(s, State::DfuAgain { awaits_start: true, .. }), "{e:?} {s:?}");
    // A restart that didn't go out (locked, not trusted, given up): Start again.
    let mut flow = Flow::new();
    for event in [seen(ipad.clone(), UsbMode::Normal), Event::Continue] {
        flow = step(app, flow, event).0;
    }
    assert!(matches!(flow.state, State::DfuAgain { awaits_start: false, .. }));
    let (flow, _) = step(app, flow, Event::RecoveryFailed("the device is locked".into()));
    assert!(matches!(flow.state, State::DfuAgain { awaits_start: true, .. }));
}

#[test]
fn the_buttons_restart_into_recovery_mode_unless_skip_recovery_is_chosen_on_their_screen() {
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let found = |flow: Flow| steps_in(app, flow, vec![seen(ipad.clone(), UsbMode::Normal)]).0;
    // Continue on "Next, make room": the button is the go.
    let flow = found(Flow::new());
    assert!(flow.offers_skip_recovery(app));
    let (s, e) = step(app, flow.clone(), Event::Continue);
    assert_eq!(e.iter().filter(|e| matches!(e, Effect::EnterRecovery(_))).count(), 1, "{e:?}");
    assert!(matches!(s.state, State::DfuAgain { by_hand: false, .. }));
    // Skip recovery chosen there: the buttons' steps, no restart.
    let chosen = Options { skip_recovery: true, ..flow.options.clone() };
    let (flow, _) = step(app, flow, Event::SetOptions(chosen.clone()));
    assert!(flow.options.skip_recovery);
    let (s, e) = step(app, flow.clone(), Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{e:?}");
    assert!(matches!(s.state, State::DfuAgain { why: Again::Prepare, by_hand: true, awaits_start: false, .. }), "{:?}", s.state);
    assert!(!s.options.skip_recovery, "it belongs to the screen it was chosen on");
    assert_eq!(view_flow(app, &s).1, ScreenKind::DfuAgain);
    // Back in iOS (a try by hand that didn't take): the steps again, no Start.
    let (s2, _) = step(app, s.clone(), Event::Detached { id: ipad.id.clone() });
    let (s2, e) = step(app, s2, seen(ipad.clone(), UsbMode::Normal));
    assert!(e.iter().all(|e| !matches!(e, Effect::EnterRecovery(_))) && matches!(s2.state, State::DfuAgain { by_hand: true, awaits_start: false, .. }));
    // DFU mode by hand: the round goes on.
    let (s, _) = step(app, s, Event::Detached { id: ipad.id.clone() });
    let (s, e) = step(app, s, dfu(ipad6()));
    let boot = Effect::BootIpadosWithOverlay(ipad.id.clone());
    assert!(e.contains(&boot) || s.boot_waiting == Some(boot), "{e:?}");
    // Skip (and its confirmation) on the same screen goes the same way.
    let (s, e) = steps_in(app, flow.clone(), vec![Event::Skip, Event::ConfirmSkip]);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))) && matches!(s.state, State::DfuAgain { why: Again::Install, by_hand: true, .. }), "{e:?} {:?}", s.state);
    // The option is gone once the screen is: another screen restarts as ever.
    let (away, _) = step(app, flow, Event::Detached { id: ipad.id.clone() });
    assert!(!away.options.skip_recovery);
    // A board's usbliter8 path never restarts into recovery mode: nothing to skip there.
    let phone = on(xr(), "18.3.2");
    let (flow, _) = step(App::Launcher, Flow::new(), seen(phone, UsbMode::Normal));
    assert!(!flow.offers_skip_recovery(App::Launcher));
    // In DFU mode there is no recovery to skip.
    let (flow, _) = step(app, Flow::new(), dfu(ipad6()));
    assert!(!flow.offers_skip_recovery(app));
}

#[test]
fn skip_recovery_is_offered_wherever_a_button_restarts_into_recovery_mode() {
    let ipad = on(ipad6(), "16.5");
    let at_ios = |state: State| Flow { at: Some((ipad.id.clone(), UsbMode::Normal)), state, ..Flow::new() };
    // The launcher's Found, the split done ("Your iPad is ready"), the
    // interrupted split, a failed install's Try again, and a round waiting
    // for Start after a start that didn't work.
    for (app, state) in [
        (App::Launcher, State::Found { device: ipad.clone(), mode: UsbMode::Normal, confirm_skip: false, restart: false }),
        (App::Installer, State::SplitDone { device: ipad.clone(), omarchy_gb: 32 }),
        (App::Installer, State::InstallFailed { device: ipad.clone() }),
        (App::Installer, State::DfuAgain { device: ipad.clone(), why: Again::Retry, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false }),
    ] {
        let flow = at_ios(state.clone());
        assert!(flow.offers_skip_recovery(app), "{state:?}");
        let (s, e) = step(app, flow.clone(), match state { State::InstallFailed { .. } => Event::Retry, _ => Event::Continue });
        assert!(e.contains(&Effect::EnterRecovery(ipad.id.clone())), "{state:?}: {e:?}");
        let _ = s;
        let mut chosen = flow.clone();
        chosen.options.skip_recovery = true;
        let (s, e) = step(app, chosen, match state { State::InstallFailed { .. } => Event::Retry, _ => Event::Continue });
        assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{state:?}: {e:?}");
        assert!(matches!(s.state, State::DfuAgain { by_hand: true, .. }), "{state:?}: {:?}", s.state);
    }
    // Where no button restarts into recovery mode: no Skip recovery.
    let flow = at_ios(State::HelperSteps { device: ipad.clone() });
    assert!(!flow.offers_skip_recovery(App::Installer));
}

#[test]
fn the_command_line_waits_for_enter_before_every_restart_into_recovery_mode() {
    // Options::wait_for_start: Continue on Found leads to the round's
    // screen, and only Start (Enter) restarts the device.
    let app = App::Launcher;
    let ipad = on(ipad6(), "16.5");
    let mut flow = Flow::new();
    flow.options.wait_for_start = true;
    let (flow, _) = step(app, flow, seen(ipad.clone(), UsbMode::Normal));
    // The command line's own Options keep it.
    let (flow, _) = step(app, flow, Event::SetOptions(Options::default()));
    assert!(flow.options.wait_for_start);
    let (flow, e) = step(app, flow, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{e:?}");
    assert!(matches!(flow.state, State::DfuAgain { awaits_start: true, .. }), "{:?}", flow.state);
    let (_, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad.id.clone())]);
    // From Orchard Linux (`orchard dfu enter`): the same before the restart.
    let mut flow = Flow::new();
    flow.options = Options { stop_in_dfu: true, wait_for_start: true, ..Options::default() };
    let (flow, _) = step(app, flow, seen(ipad6(), UsbMode::Installed));
    let (flow, e) = step(app, flow, Event::Continue);
    assert!(e.is_empty() && matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), awaits_start: true, .. }), "{e:?}");
    let (_, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(ipad6().id)]);
}

#[test]
fn start_in_ios_restarts_into_recovery_mode_and_the_guided_hold_waits_for_start_again() {
    // After a start that didn't work the round waits in iOS for Start: that
    // press sends it into recovery mode, where the guided run waits for
    // Start again, so its steps can be read before anything counts down.
    let app = App::Installer;
    let ipad = on(ipad6(), "16.5");
    let ios = Ctx { at: Some(UsbMode::Normal), ..Ctx::default() };
    let (s, _) = update_with(app, &ios, State::WaitingForIpados { device: ipad.clone(), slow: false }, Event::ChainFailed("it restarted".into()));
    assert!(matches!(s, State::DfuAgain { awaits_start: true, .. }));
    let (s, e) = update_with(app, &ios, s, Event::Continue);
    assert_eq!(e, vec![Effect::EnterRecovery(ipad.id.clone())]);
    assert!(matches!(s, State::DfuAgain { started: true, .. }));
    // On its way: off USB, then in recovery mode, where the steps wait
    // (auto-boot set first, as for any device seen there): nothing counts
    // down before Start.
    let (s, _) = update(app, s, Event::Detached { id: ipad.id.clone() });
    assert!(matches!(s, State::DfuAgain { started: true, .. }), "kept off USB");
    let (s, e) = update(app, s, recovery(ipad6()));
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad.id.clone())]);
    assert_eq!(phase(&s), Some(recovery::Phase::ready()));
    assert!(matches!(s, State::DfuAgain { started: false, .. }));
    let (s, e) = update(app, s, Event::Continue);
    assert_eq!(e, vec![Effect::PrepareRecovery(ipad.id.clone())]);
    assert_eq!(phase(&s), Some(recovery::Phase::GetReady));
    // The hold follows on its timer, and the restart from recovery mode.
    let (s, _) = update(app, s, Event::Timeout);
    assert_eq!(phase(&s), Some(recovery::Phase::Hold));
    let (s, e) = update(app, s, Event::Timeout);
    assert_eq!(e, vec![Effect::RestartFromRecovery(ipad.id.clone())]);
    assert_eq!(phase(&s), Some(recovery::Phase::Restarted));
    // Back in recovery mode after that attempt: Start again, as ever.
    let s = run(app, s, vec![Event::Timeout, Event::Detached { id: ipad.id.clone() }, Event::Timeout]).0;
    let (s, _) = update(app, s, recovery(ipad6()));
    assert_eq!(phase(&s), Some(recovery::Phase::Ready { again: true, problem: None }));
    // Back in iOS before it got there: no guided run waits any more.
    let s = State::DfuAgain { device: ipad.clone(), why: Again::Retry, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false };
    let (s, _) = update_with(app, &ios, s, Event::Continue);
    let (s, _) = update(app, s, Event::Detached { id: ipad.id.clone() });
    let (s, _) = update(app, s, seen(ipad.clone(), UsbMode::Normal));
    assert!(matches!(s, State::DfuAgain { started: false, awaits_start: true, .. }));
}

#[test]
fn erase_ipados_offers_skip_recovery_in_its_options() {
    let app = App::Installer;
    let (flow, _) = steps(app, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout: too_small() }]);
    let mut flow = flow;
    flow.at = Some((ipad6().id, UsbMode::Normal));
    assert!(!flow.offers_skip_recovery(app), "the split itself restarts nothing");
    let (flow, _) = step(app, flow, Event::AskWholeIpad(true));
    assert!(flow.confirming_whole && flow.offers_skip_recovery(app));
    // As it is: Erase iPadOS restarts it into recovery mode.
    let (plain, e) = steps_in(app, flow.clone(), vec![Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
    assert!(e.contains(&Effect::EnterRecovery(ipad6().id)), "{e:?}");
    assert!(plain.whole_ipad);
    // Skip recovery chosen in its Options: the buttons' steps instead.
    let chosen = Options { skip_recovery: true, ..flow.options.clone() };
    let (flow, _) = step(app, flow, Event::SetOptions(chosen));
    let (s, e) = steps_in(app, flow.clone(), vec![Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{e:?}");
    assert!(matches!(s.state, State::DfuAgain { why: Again::Install, by_hand: true, .. }), "{:?}", s.state);
    assert!(s.whole_ipad && !s.options.skip_recovery);
    // Cancel closes the dialog, and the choice with it.
    let (s, _) = step(app, flow, Event::Cancel);
    assert!(!s.confirming_whole && !s.options.skip_recovery);
}

#[test]
fn a11_with_passcode_prefers_dopamine_and_blocks_palera1n_before_dfu() {
    use rules::{default_helper, found, helper, passcode_blocks_palera1n, passcode_message, Next, Options, OptionsFor};
    let a11 = Device {
        id: DeviceId("0xA11".into()),
        board: "d221".into(),
        name: "iPhone X".into(),
        model: Model::IphoneNoHome,
        sequence: Sequence::VolumeSequence,
        a11: true,
        passcode: Some(true),
        ..on(ipad6(), "16.7.10")
    };
    let plain = Options::default();
    // Dopamine fits on 16.7.10 and keeps the passcode, so it becomes the default on A11.
    assert_eq!(default_helper(&a11), Some(Helper::Dopamine));
    assert_eq!(helper(&plain, &a11), Some(Helper::Dopamine));
    assert!(!passcode_blocks_palera1n(&plain, &a11));
    assert_eq!(found(App::Installer, &plain, &a11, UsbMode::Normal, false).next, Next::RoomWithHelperApp);

    // Explicitly choosing palera1n on A11 with a passcode blocks Continue before DFU.
    let palera1n = Options { helper: Some(Helper::Palera1n), ..plain.clone() };
    assert!(passcode_blocks_palera1n(&palera1n, &a11));
    let view = found(App::Installer, &palera1n, &a11, UsbMode::Normal, false);
    assert_eq!((view.next, view.can_continue, view.can_skip, view.options), (Next::PasscodeBlocksPalera1n, false, false, Some(OptionsFor::Helper)));
    assert!(passcode_message(&a11).contains("since the last restore"));

    // iOS 15 omits the iOS 16+ restore sentence.
    let a11_ios15 = on(a11.clone(), "15.8.3");
    assert!(passcode_message(&a11_ios15).contains("Face ID / Touch ID & Passcode"));
    assert!(!passcode_message(&a11_ios15).contains("since the last restore"));

    // With the passcode off Dopamine stays the default (the phone doesn't
    // tell whether one was set before); palera1n by name is unblocked.
    let no_passcode = Device { passcode: Some(false), ..a11.clone() };
    assert_eq!(default_helper(&no_passcode), Some(Helper::Dopamine));
    // Where Dopamine doesn't fit the version, the data's order goes on.
    assert_eq!(default_helper(&on(no_passcode.clone(), "26.2")), Some(Helper::Palera1n));
    assert!(!passcode_blocks_palera1n(&palera1n, &no_passcode));
    assert!(found(App::Installer, &palera1n, &no_passcode, UsbMode::Normal, false).can_continue);

    // Non-A11 chips are completely unchanged even with a passcode set.
    let a10_passcode = Device { passcode: Some(true), ..on(ipad6(), "16.7.10") };
    assert_eq!(default_helper(&a10_passcode), Some(Helper::Palera1n));
    assert!(!passcode_blocks_palera1n(&palera1n, &a10_passcode));
    assert!(found(App::Installer, &palera1n, &a10_passcode, UsbMode::Normal, false).can_continue);

    // Reducer refuses Event::Continue when palera1n is blocked by an A11 passcode.
    let (flow, _) = steps(App::Installer, vec![Event::Started, Event::SetOptions(palera1n), seen(a11.clone(), UsbMode::Normal)]);
    let (after, effects) = step(App::Installer, flow.clone(), Event::Continue);
    assert!(effects.is_empty(), "{effects:?}");
    assert!(matches!(after.state, State::Found { .. }));

    // Entering DFU carries the passcode state seen in iOS; turning it off in iOS clears it.
    let (in_dfu, _) = step(App::Installer, after, seen(Device { passcode: None, ..a11.clone() }, UsbMode::Dfu));
    assert_eq!(in_dfu.state.device().and_then(|d| d.passcode), Some(true));
    let (cleared, _) = step(App::Installer, in_dfu, seen(no_passcode, UsbMode::Normal));
    assert_eq!(cleared.state.device().and_then(|d| d.passcode), Some(false));
}

/// orchard#943: the launch gave up (the iPad came back running iPadOS while
/// gaster still ran) and the flow went on to DFU mode again. Every step
/// that leaves a start under way says so, in both apps, so the driver ends
/// the tool still running for it; a step into a start, or one that stays
/// in it, does not.
#[test]
fn leaving_a_start_under_way_is_seen_in_both_apps() {
    let app = App::Launcher;
    let (flow, _) = step(app, Flow::new(), dfu(ipad6()));
    let (launching, effects) = step(app, flow.clone(), Event::Continue);
    assert!(matches!(launching.state, State::Launching { .. }) && matches!(effects[..], [Effect::ListEntries(_)]), "{effects:?}");
    assert!(launching.start_under_way() && !launching.left_start(&flow));
    // Still launching: a new attempt and the device dropping off USB.
    let (attempt, _) = step(app, launching.clone(), Event::StartAttempt(2));
    assert!(!attempt.left_start(&launching));
    let (gone, _) = step(app, launching.clone(), Event::Detached { id: ipad6().id });
    assert!(matches!(gone.state, State::Launching { .. }) && !gone.left_start(&launching), "{:?}", gone.state);
    // As in the report: back in iPadOS, DFU mode again.
    let (again, _) = step(app, launching.clone(), seen(ipad6(), UsbMode::Normal));
    assert!(matches!(again.state, State::DfuAgain { .. }), "{:?}", again.state);
    assert!(again.left_start(&launching));
    // Into the start again from there is no leaving.
    let (relaunch, _) = step(app, again.clone(), dfu(ipad6()));
    assert!(matches!(relaunch.state, State::Launching { .. }) && !relaunch.left_start(&again));
    // The start failing, and going on to the entries, leave it too.
    let (failed, _) = step(app, launching.clone(), Event::ChainFailed("gaster: tool time limit is up".into()));
    assert!(failed.left_start(&launching));
    let (listed, _) = step(app, launching.clone(), Event::EntriesListed(vec![entry("a", "Omarchy A", true), entry("b", "B", false)]));
    assert!(matches!(listed.state, State::ChooseEntry { .. }) && listed.left_start(&launching), "{:?}", listed.state);
    // The installer's start of its install system, given up the same way.
    let ipad = on(ipad6(), "16.5");
    let mut waiting = Flow::new();
    waiting.state = State::CreateAccount { device: ipad.clone(), account: Account::default(), env: None, erase_approved: false, slow: false };
    let (gave_up, _) = step(App::Installer, waiting.clone(), Event::ChainFailed("it restarted".into()));
    assert!(matches!(gave_up.state, State::DfuAgain { .. }) && gave_up.left_start(&waiting), "{:?}", gave_up.state);
    let mut ipados = Flow::new();
    ipados.state = State::WaitingForIpados { device: ipad, slow: false };
    let (gave_up, _) = step(App::Installer, ipados.clone(), Event::ChainFailed("it restarted".into()));
    assert!(gave_up.left_start(&ipados));
}

// ---- The Fire TV Stick (1.2's link, 5.23, 11.1, 11.8f, 12.1, 12.3f) ----

/// The Fire TV Stick (2nd generation) (tank) as the data describes it
/// before USB shows it: no id yet; Omarchy A takes its whole storage.
fn tank() -> Device {
    Device {
        id: DeviceId(String::new()),
        board: "tank".into(),
        name: "Fire TV Stick (2nd generation)".into(),
        model: Model::FireTvStick,
        sequence: Sequence::Cable,
        support: Support::Supported,
        os: OsVersion::Unknown,
        routes: Routes::default(),
        arm: true,
        a11: false,
        passcode: None,
        whole_device: true,
    }
}

/// The stick in its boot ROM's download mode: known by its ME_ID's hash.
fn tank_seen() -> Device {
    Device { id: DeviceId("me-1f2e".into()), ..tank() }
}

/// What the install system reads off the stick: an 8 GB eMMC.
fn emmc() -> Layout {
    Layout { total_gb: 8, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] }
}

/// What the install system reads off a disk file this computer serves: 32 GB, empty.
fn disk_file() -> Layout {
    Layout { total_gb: 32, ..emmc() }
}

fn with_tank() -> Flow {
    Flow { download_boards: vec![tank()], ..Flow::new() }
}

#[test]
fn the_stick_goes_from_the_link_to_its_steps_and_installs_without_a_press() {
    // 1.2's link: the steps (5.23), opened, nothing to press; the board's
    // files are fetched meanwhile.
    let (flow, e) = steps_from(with_tank(), vec![Event::DownloadSteps("tank".into())]);
    assert!(matches!(&flow.state, State::DownloadSteps { device } if device.board == "tank"), "{:?}", flow.state);
    let (device, kind) = view_flow(App::Installer, &flow);
    assert_eq!(kind, ScreenKind::DownloadSteps);
    assert!(device.open && device.visible && device.buttons.is_none() && !device.rings);
    assert_eq!(flow.assets.board.as_deref(), Some("tank"));
    assert!(!fetches(&e).is_empty(), "{e:?}");
    // Enter on 5.23 starts nothing.
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::DownloadSteps { .. }) && e.is_empty(), "{e:?}");
    // In download mode: the install system at once (11.1 with its name).
    let (flow, e) = step(App::Installer, flow, seen(tank_seen(), UsbMode::PwnedDfu));
    assert!(matches!(&flow.state, State::CreateAccount { device, env: None, .. } if device.id == tank_seen().id), "{:?}", flow.state);
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)), "{e:?}");
    assert_eq!(flow.ctx().at, Some(UsbMode::PwnedDfu));
    // Its subtitle names it (the device's kind is global: words_for).
    assert_eq!(words_for(5, "Your iPad is getting ready in the meantime."), "Your Fire TV Stick is getting ready in the meantime.");
}

#[test]
fn the_stick_takes_its_whole_storage_with_no_split_and_asks_before_anything_is_written() {
    let mut flow = with_tank();
    flow.state = State::CreateAccount { device: tank_seen(), account: Account::default(), env: None, erase_approved: false, slow: false };
    // Its storage has nothing outside a system to split off: still no
    // plan is written before 11.8f is approved, and no room is asked for.
    let (flow, e) = steps_from(flow, vec![Event::Space(Space::of(Some(20_000_000_000), None)), Event::EnvReady { layout: emmc() }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
    assert!(!e.contains(&Effect::PrepareInstall), "{e:?}");
    let (flow, e) = steps_from(flow, vec![Event::EditAccount(account()), Event::Continue]);
    assert!(matches!(&flow.state, State::ConfirmErase { layout, approved: false, .. } if *layout == emmc()), "{:?}", flow.state);
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::ConfirmErase);
    // Install only once approved: the plan, then the install.
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::ConfirmErase { .. }) && e.is_empty());
    let (flow, _) = steps_from(flow, vec![Event::Approve(true), Event::Continue]);
    assert!(matches!(flow.state, State::Installing { percent: 0, .. }), "{:?}", flow.state);
    // The plan, then the install, once the system's files are here.
    assert!(flow.write_waiting && flow.start_waiting == Some(account()));
    let (state, e) = update(App::Installer, State::ConfirmErase { device: tank_seen(), account: account(), layout: emmc(), approved: true }, Event::Continue);
    assert!(matches!(state, State::Installing { .. }));
    assert_eq!(e, vec![Effect::PrepareInstall, Effect::StartInstall(account())]);
    // 12.1: the backup first, then the eMMC.
    let (flow, _) = step(App::Installer, flow, Event::BackupProgress(40));
    assert_eq!(flow.backup, Some(40));
    let (flow, _) = step(App::Installer, flow, Event::InstallProgress(12));
    assert_eq!(flow.backup, None);
    let (flow, _) = step(App::Installer, flow, Event::BackupProgress(90));
    assert_eq!(flow.backup, None, "not once the system is being written");
    let (flow, _) = step(App::Installer, flow, Event::InstallFinished { ok: true });
    assert!(matches!(flow.state, State::Starting { .. }));
    // 12.3f: the stick in its Starting state looks like Off.
    let (device, _) = view_flow(App::Installer, &flow);
    assert_eq!((device.screen, device.glyph, device.tint), (Screen::Off, Glyph::None, Tint::Neutral));
    assert_eq!(after_install(Model::FireTvStick), Some("Plug the stick into your TV."));
    assert_eq!(after_install(Model::IpadHome), None);
    assert_eq!(starts_by_itself(Model::Galaxy, "Omarchy A").as_deref(), Some("After a restart your Galaxy starts Omarchy A by itself."));
    assert_eq!(starts_by_itself(Model::IpadHome, "Omarchy A"), None);
    let galaxy = Device { model: Model::Galaxy, whole_device: false, ..tank_seen() };
    assert_eq!(
        install_failed_text(Some(&galaxy), false, false),
        "Something went wrong while writing it. Android's data may be erased. Run the install again."
    );
}

#[test]
fn a_stick_refused_before_anything_is_written_says_so_and_goes_to_download_mode_again() {
    // 11.1 or 12.1: a refusal at the stick's check or before the first
    // write (no Amazon update known that fits it).
    let mut flow = with_tank();
    flow.state = State::Installing { device: tank_seen(), percent: 0, link: Link::Up, streamed: false, step: None };
    let (flow, _) = step(App::Installer, flow, Event::BackupProgress(0));
    let (flow, _) = step(App::Installer, flow, Event::InstallRefusedUntouched("No known Amazon update matches this Fire TV Stick yet.".into()));
    assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    assert!(flow.install_untouched);
    assert_eq!(flow.install_problem.as_deref(), Some("No known Amazon update matches this Fire TV Stick yet."));
    assert_eq!(install_failed_text(flow.state.device(), flow.install_untouched, false), "Nothing was written to the Fire TV Stick.");
    // The same on the account form, where the check runs.
    let mut form = with_tank();
    form.state = State::CreateAccount { device: tank_seen(), account: Account::default(), env: None, erase_approved: false, slow: false };
    let (form, _) = step(App::Installer, form, Event::InstallRefusedUntouched("boot0 does not start with EMMC_BOOT".into()));
    assert!(matches!(form.state, State::InstallFailed { .. }) && form.install_untouched, "{:?}", form.state);
    // Try again: its way into download mode (5.23), where its install system starts by itself.
    let (flow, e) = step(App::Installer, flow, Event::Retry);
    assert!(matches!(&flow.state, State::DownloadSteps { device } if device.board == "tank"), "{:?}", flow.state);
    assert!(e.is_empty(), "{e:?}");
    assert!(!flow.install_untouched && flow.install_problem.is_none());
}

#[test]
fn a_stick_that_failed_while_writing_says_its_backup_is_here() {
    let mut flow = with_tank();
    flow.state = State::Installing { device: tank_seen(), percent: 40, link: Link::Up, streamed: false, step: None };
    let (flow, _) = step(App::Installer, flow, Event::InstallRefused("/dev/mmcblk0 reads back differently at 0x100000".into()));
    assert!(matches!(flow.state, State::InstallFailed { .. }) && !flow.install_untouched);
    assert_eq!(
        install_failed_text(flow.state.device(), flow.install_untouched, false),
        "Something went wrong while writing it. The backup of the stick is on this computer."
    );
    // Every other device: as before, its own system untouched (in the
    // words of the device on the cable, a global other tests change).
    let kept = |text: String| text.starts_with("Something went wrong while writing it. ") && text.ends_with(" and your data weren't touched.");
    assert!(kept(install_failed_text(None, false, false)));
    let ipad = Device { whole_device: false, model: Model::IpadHome, ..tank_seen() };
    assert!(kept(install_failed_text(Some(&ipad), true, false)), "untouched is a whole device's word only");
}

#[test]
fn a_disk_install_that_failed_says_nothing_on_the_stick_was_changed() {
    // An install into a disk file makes no backup and writes nothing to
    // the stick, untouched or not.
    for untouched in [false, true] {
        assert_eq!(install_failed_text(Some(&tank_seen()), untouched, true), "Nothing on the Fire TV Stick was changed.");
    }
    // The eMMC's texts stay as they are.
    assert_eq!(install_failed_text(Some(&tank_seen()), true, false), "Nothing was written to the Fire TV Stick.");
    assert_eq!(install_failed_text(Some(&tank_seen()), false, false), "Something went wrong while writing it. The backup of the stick is on this computer.");
    // The iPad's too, a disk file or not.
    let kept = |text: String| text.starts_with("Something went wrong while writing it. ") && text.ends_with(" and your data weren't touched.");
    let ipad = Device { whole_device: false, model: Model::IpadHome, ..tank_seen() };
    assert!(kept(install_failed_text(Some(&ipad), false, true)));
    assert!(kept(install_failed_text(None, false, true)));
}

#[test]
fn a_disk_install_goes_on_with_the_install_system_running_on_the_stick() {
    // Running from before (an install onto its eMMC): the worker adds the
    // disk interface there, and the stick leaves USB and comes back with
    // it; the install goes on from what it reports, as for any running
    // install system. Nothing is started again.
    let running = Device { id: DeviceId("818ab817bda5".into()), ..tank_seen() };
    let flow = Flow { disk_install: true, ..with_tank() };
    let (flow, e) = steps_from(flow, vec![seen(running.clone(), UsbMode::Install), Event::Detached { id: running.id.clone() }, seen(running.clone(), UsbMode::Install)]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Install, .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{e:?}");
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk_file() });
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{e:?}");
    // Where that can't be done: 3.9, nothing on the stick changed, and Try
    // again goes the stick's way into download mode (5.23).
    let (flow, _) = step(App::Installer, flow, Event::InstallRefused("the install system running on the device has no disk interface, and adding it failed".into()));
    assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    assert_eq!(install_failed_text(flow.state.device(), flow.install_untouched, flow.disk_install), "Nothing on the Fire TV Stick was changed.");
    let (flow, _) = step(App::Installer, flow, Event::Retry);
    assert!(matches!(flow.state, State::DownloadSteps { .. }), "{:?}", flow.state);
}

#[test]
fn a_disk_install_on_a_stick_whose_install_system_has_another_disk_starts_it_again() {
    // The running install system already serves an earlier run's disk: the
    // worker restarts it (nothing is said to the flow), the stick leaves
    // and comes back in its boot ROM's download mode (its eMMC doesn't
    // start), and the install system starts from there with this run's disk.
    let running = Device { id: DeviceId("818ab817bda5".into()), ..tank_seen() };
    let flow = Flow { disk_install: true, ..with_tank() };
    let (flow, _) = step(App::Installer, flow, seen(running.clone(), UsbMode::Install));
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Install, .. }), "{:?}", flow.state);
    let (flow, _) = steps_from(flow, vec![Event::DiskFile("/disks/omarchy-a-tank.img".into()), Event::Detached { id: running.id.clone() }]);
    assert!(matches!(flow.state, State::Connect), "{:?}", flow.state);
    let (flow, e) = step(App::Installer, flow, seen(tank_seen(), UsbMode::PwnedDfu));
    assert!(matches!(&flow.state, State::CreateAccount { device, env: None, .. } if device.id == tank_seen().id), "{:?}", flow.state);
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)), "{e:?}");
    // Its install system then reports as any: the account, then the install.
    let (flow, _) = steps_from(flow, vec![seen(running.clone(), UsbMode::Install), Event::EnvReady { layout: disk_file() }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
    assert_eq!(flow.disk_file.as_deref(), Some("/disks/omarchy-a-tank.img"));
}

/// Henrik's session of 2026-12-23 with his Fire TV Stick (its eMMC dead),
/// in its order, the runtime's part as the events it sends:
/// 1. the window: the stick in download mode, its install system for the
///    eMMC, whose check finds no eMMC: "Nothing was written…"; the window
///    quits and the install system keeps running;
/// 2. `orchard install --disk --device tank`: the running install system
///    (its disk interface added: it leaves and comes back), the disk file
///    replaced, the install to its end;
/// 3. the same again with that install system, which has run 2's disk: it
///    is started again (it leaves, the boot ROM's download mode), and the
///    install goes to its end from there.
/// After every step: no state waits for a file nothing fetches.
#[test]
fn henriks_fire_tv_stick_session_goes_to_its_end() {
    let edge_first = vec![System {
        id: "omarchy-a".into(),
        name: "Omarchy A".into(),
        channels: vec![offer(Channel::Edge, Orchard::Dev), offer(Channel::Stable, Orchard::Dev)],
        formerly: Vec::new(),
        unavailable: Default::default(),
    }];
    // Every step: a file the install waits for is being fetched.
    let check = |flow: &Flow, at: &str| {
        if let Some(asset) = flow.waiting_for() {
            assert!(matches!(flow.assets.get(asset), AssetState::Fetching | AssetState::Failed(..)), "{at}: waits for {asset:?}, which nothing fetches ({:?})", flow.assets.get(asset));
        }
    };
    let drive = |mut flow: Flow, events: Vec<Event>, at: &str| -> (Flow, Vec<Effect>) {
        let mut all = Vec::new();
        for event in events {
            let said = format!("{at}: {event:?}");
            let (next, e) = step(App::Installer, flow, event);
            check(&next, &said);
            flow = next;
            all.extend(e);
        }
        (flow, all)
    };
    let files = || [Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::KernelPackage, Asset::Chain, Asset::Palera1n].map(Event::AssetReady).to_vec();
    let running = Device { id: DeviceId("818ab817bda5".into()), ..tank_seen() };
    assert_eq!(Channel::default(), Channel::Edge, "Edge wherever nothing else was asked for");
    assert!(tank().arm, "the stick takes the 32-bit root (the runtime's part: exec.rs's test)");

    // 1. The window.
    let window = Flow { one_app: true, download_boards: vec![tank()], ..Flow::new() };
    let (flow, first) = drive(window, vec![Event::Started, Event::Systems(edge_first.clone()), Event::DownloadSteps("tank".into())], "window");
    assert!(matches!(flow.state, State::ChooseSystem { channel: Channel::Edge, .. }), "{:?}", flow.state);
    let (flow, e) = drive(flow, vec![Event::Continue, seen(tank_seen(), UsbMode::PwnedDfu)], "window");
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)), "{e:?}");
    assert!(first.iter().chain(&e).any(|e| *e == Effect::Fetch(Asset::RootImage)), "the root fetched: {first:?} {e:?}");
    let (flow, _) = drive(flow, vec![Event::Detached { id: tank_seen().id }, seen(running.clone(), UsbMode::Install), Event::InstallRefusedUntouched("The stick's storage doesn't answer: Linux finds no eMMC on it.".into())], "window");
    assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    assert_eq!(install_failed_text(flow.state.device(), flow.install_untouched, flow.disk_install), "Nothing was written to the Fire TV Stick.");

    // 2. The terminal, --disk, the stick still running that install system.
    let run = || Flow { disk_install: true, channel: Some(Channel::default()), download_boards: vec![tank()], ..Flow::new() };
    let to_the_end = |flow: Flow, at: &str| {
        let (flow, _) = drive(flow, vec![Event::EnvReady { layout: Layout { total_gb: 32, ..emmc() } }], at);
        assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{at}: {:?}", flow.state);
        let (flow, _) = drive(flow, files(), at);
        assert_eq!(flow.waiting_for(), None, "{at}");
        // A disk install erases nothing of the stick's: no 11.8f.
        let (flow, e) = drive(flow, vec![Event::EditAccount(account()), Event::Continue], at);
        assert!(matches!(flow.state, State::Installing { .. }), "{at}: {:?}", flow.state);
        assert_eq!(e, vec![Effect::StartInstall(account())], "{at}: the plan went at EnvReady, as for every disk");
        let (flow, _) = drive(flow, vec![Event::InstallProgress(50), Event::Streamed, Event::InstallFinished { ok: true }], at);
        assert!(matches!(flow.state, State::Starting { .. }), "{at}: {:?}", flow.state);
        flow
    };
    let (flow, e) = drive(run(), vec![Event::Started], "run 1");
    assert!(e.contains(&Effect::Fetch(Asset::RootImage)), "the root from the start: {e:?}");
    let (flow, e) = drive(flow, vec![seen(running.clone(), UsbMode::Install)], "run 1");
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Install, .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "the running one is taken: {e:?}");
    // The disk interface added: it leaves and comes back; the file replaced.
    let (flow, _) = drive(flow, vec![Event::Detached { id: running.id.clone() }, seen(running.clone(), UsbMode::Install), Event::DiskExists("/disks/omarchy-a-tank.img".into()), Event::DiskFile("/disks/omarchy-a-tank.img".into())], "run 1");
    to_the_end(flow, "run 1");

    // 3. Again, with that install system, which has run 2's disk: restarted
    // by the worker, back in the boot ROM's download mode by itself.
    let (flow, _) = drive(run(), vec![Event::Started, seen(running.clone(), UsbMode::Install), Event::DiskFile("/disks/omarchy-a-tank.img".into()), Event::Restarting(running.id.clone()), Event::Detached { id: running.id.clone() }], "run 2");
    assert!(matches!(flow.state, State::Connect), "{:?}", flow.state);
    // Connect says the run restarts it, not to plug it in.
    assert_eq!(flow.restarting.as_ref().map(|d| d.board.as_str()), Some("tank"));
    let (flow, e) = drive(flow, vec![seen(tank_seen(), UsbMode::PwnedDfu)], "run 2");
    assert!(flow.restarting.is_none(), "back");
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)), "started again by the disk route: {e:?}");
    let (flow, _) = drive(flow, vec![Event::Detached { id: tank_seen().id }, seen(running.clone(), UsbMode::Install)], "run 2");
    let flow = to_the_end(flow, "run 2");
    assert_eq!(flow.disk_file.as_deref(), Some("/disks/omarchy-a-tank.img"));
    // Had it failed there: a disk install's words.
    assert_eq!(install_failed_text(flow.state.device(), false, true), "Nothing on the Fire TV Stick was changed.");
}

/// A disk install ends as every install: on an iPad as on the stick, the
/// installed system starts (12.3), with no consent for the device's own
/// storage (nothing of it is written) and no restart into its own system.
#[test]
fn a_disk_install_ends_in_the_started_system_on_every_device() {
    for device in [ipad6(), tank_seen()] {
        let mut flow = Flow { disk_install: true, ..Flow::new() };
        flow.state = State::CreateAccount { device: device.clone(), account: Account::default(), env: None, erase_approved: false, slow: false };
        assert_eq!(target(&device, true), Target::DiskFile);
        let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk_file() });
        assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{}: {:?}", device.board, flow.state);
        assert!(flow.write_waiting || e.contains(&Effect::PrepareInstall), "{}: the plan as for every disk: {e:?}", device.board);
        let (flow, _) = steps_from(flow, vec![Event::EditAccount(account()), Event::Continue]);
        assert!(matches!(flow.state, State::Installing { .. }), "{}: no 11.8f: {:?}", device.board, flow.state);
        let (flow, _) = step(App::Installer, flow, Event::InstallFinished { ok: true });
        assert!(matches!(flow.state, State::Starting { .. }), "{}: {:?}", device.board, flow.state);
    }
    assert_eq!(target(&tank_seen(), false), Target::WholeDevice);
    assert_eq!(target(&ipad6(), false), Target::Split);
}

#[test]
fn linux_running_says_how_the_device_gets_back() {
    assert_eq!(linux_running_text(Model::FireTvStick), "To install again, unplug your Fire TV Stick and plug it back in.");
    assert_eq!(linux_running_text(Model::IpadHome), "To install again, shut down Linux and start your iPad normally.");
}

#[test]
fn a_device_with_its_own_system_kept_installs_as_before() {
    // The same storage on an iPad (whole_device false): no erase to ask
    // for, the plan as soon as the install system is up.
    let mut flow = Flow::new();
    flow.state = State::CreateAccount { device: ipad6(), account: Account::default(), env: None, erase_approved: false, slow: false };
    let room = Layout { goes: None, outside_bytes: 64_000_000_000, ..fresh() };
    let (flow, e) = steps_from(flow, vec![Event::EnvReady { layout: room }]);
    assert!(e.contains(&Effect::PrepareInstall) || flow.write_waiting, "{e:?}");
    let (flow, _) = steps_from(flow, vec![Event::EditAccount(account()), Event::Continue]);
    assert!(matches!(flow.state, State::Installing { .. }), "{:?}", flow.state);
}

#[test]
fn the_stick_found_in_download_mode_on_connect_installs_at_once() {
    let (flow, e) = steps_from(with_tank(), vec![seen(tank_seen(), UsbMode::PwnedDfu)]);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)));
    // The launcher waits for its own Start, as on any device.
    let (s, e) = update(App::Launcher, State::Connect, seen(tank_seen(), UsbMode::PwnedDfu));
    assert!(matches!(s, State::Found { .. }) && e.is_empty());
    // An iPad in pwned DFU mode is found, as before.
    let (s, _) = update(App::Installer, State::Connect, seen(ipad6(), UsbMode::PwnedDfu));
    assert!(matches!(s, State::Found { .. }));
}

#[test]
fn another_apple_device_on_usb_never_holds_the_sticks_start() {
    // The boot ROM leaves download mode soon; the stick's start goes to
    // its own session, as iBSS goes to its device.
    let (flow, _) = steps_from(with_tank(), vec![Event::DownloadSteps("tank".into()), Event::Others(vec![Other { name: "iPad (6th generation)".into(), mode: "ios".into(), held_by: None }])]);
    let (flow, e) = step(App::Installer, flow, seen(tank_seen(), UsbMode::PwnedDfu));
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)) && flow.held.is_empty(), "{e:?}");
}

#[test]
fn another_device_on_the_sticks_steps_is_found_as_on_connect() {
    let (flow, _) = steps_from(with_tank(), vec![Event::DownloadSteps("tank".into())]);
    let (flow, e) = step(App::Installer, flow, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert!(matches!(&flow.state, State::Found { device, .. } if device.board == "j71b"), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))));
    // Only a board the data starts from download mode has the steps.
    let (flow, _) = steps_from(with_tank(), vec![Event::DownloadSteps("j71b".into())]);
    assert!(matches!(flow.state, State::Connect));
}

#[test]
fn the_one_app_chooses_the_system_before_the_sticks_steps() {
    // Nothing may wait once the stick is in download mode, so the system
    // is chosen first, then its steps.
    let mut flow = Flow { one_app: true, download_boards: vec![tank()], ..Flow::new() };
    for event in [Event::Started, Event::Systems(systems()), Event::DownloadSteps("tank".into())] {
        flow = step(App::Installer, flow, event).0;
    }
    assert!(matches!(&flow.state, State::ChooseSystem { device, .. } if device.board == "tank"), "{:?}", flow.state);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::DownloadSteps { .. }), "{:?}", flow.state);
    assert!(flow.system.as_ref().is_some_and(|c| c.id == "omarchy-a"));
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{e:?}");
    assert_eq!(flow.app_for(App::Installer), App::Installer);
    // And from there as in the installer.
    let (flow, e) = step(App::Installer, flow, seen(tank_seen(), UsbMode::PwnedDfu));
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
    assert!(e.contains(&Effect::BootInstallEnv(tank_seen().id)), "{e:?}");
}

#[test]
fn the_sticks_steps_and_words_are_the_approved_ones() {
    use recovery::Part::{Button, Text};
    let rows = recovery::download_rows(Model::FireTvStick);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].0, vec![Text("Unplug the stick and open its case")]);
    assert_eq!(rows[1].0, vec![Text("Connect the "), Button("CLK"), Text(" and "), Button("GND"), Text(" points with tweezers")]);
    assert_eq!(rows[2].0, vec![Text("Keep them connected while plugging the stick back in")]);
    assert_eq!(rows[3].0, vec![Text("Let go when this window changes")]);
    assert!(rows.iter().all(|r| r.1.is_none()), "no durations: nothing is timed");
    assert!(recovery::download_rows(Model::IpadHome).is_empty());
    assert_eq!(download_link(&tank()), "Installing on a Fire TV Stick?");
    assert_eq!(download_title(&tank()), "Put your Fire TV Stick in download mode");
    assert_eq!(download_notice(Model::FireTvStick), Some(("Protect the CLK pad", "Touch it lightly: if it tears off, the stick won't start again.")));
    assert_eq!(whole_device_body(&tank(), "Omarchy A"), "Fire OS and its data are erased, and Omarchy A takes the whole stick. A backup of the stick goes to this computer first.");
    assert_eq!(whole_device_alert_title(&tank(), &emmc()), "Fire OS (8 GB) will be erased");
    assert_eq!(whole_device_row(&tank(), &emmc()), ("Fire OS", "eMMC", 8));
    assert_eq!(WHOLE_DEVICE_APPROVE, "I approve these changes.");
    assert_eq!(resize_refusal(Model::FireTvStick, "Omarchy A"), "Nothing on the Fire TV Stick to resize: Omarchy A takes the whole stick.");
}

/// "Choose a system" open before orchard's list is in (the stick's way in,
/// 1.2's link, can be that quick): when the list comes, the system's first
/// channel is the one selected (Omarchy A's edge), not Channel's default
/// (stable) that stood in without a list. A channel picked once the list
/// was there stays when the list comes again.
#[test]
fn a_list_coming_after_the_screen_selects_the_first_channel() {
    let edge_first = vec![System {
        id: "omarchy-a".into(),
        name: "Omarchy A".into(),
        channels: vec![offer(Channel::Edge, Orchard::Dev), offer(Channel::Stable, Orchard::Dev)],
        formerly: Vec::new(),
        unavailable: Default::default(),
    }];
    let mut flow = Flow { one_app: true, ..Flow::new() };
    for event in [Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install, Event::Systems(edge_first.clone())] {
        flow = step(App::Installer, flow, event).0;
    }
    assert!(matches!(flow.state, State::ChooseSystem { channel: Channel::Edge, .. }), "{:?}", flow.state);
    let flow = step(App::Installer, flow, Event::SetChannel(Channel::Stable)).0;
    let flow = step(App::Installer, flow, Event::Systems(edge_first)).0;
    assert!(matches!(flow.state, State::ChooseSystem { channel: Channel::Stable, .. }), "{:?}", flow.state);
}

/// The plug is asked for once a start took too long with nothing on USB, and
/// never where the cable is the device's power.
#[test]
fn a_start_that_never_came_back_is_lost() {
    let mut flow = Flow::new();
    let waits = |device: Device, slow| State::CreateAccount { device, account: Account::default(), env: None, erase_approved: false, slow };
    flow.state = waits(ipad6(), true);
    assert!(flow.start_lost(false));
    flow.at = Some((ipad6().id, UsbMode::Dfu));
    assert!(!flow.start_lost(false), "still there: the exploit is at work");
    flow.at = None;
    flow.state = waits(ipad6(), false);
    assert!(!flow.start_lost(false));
    flow.state = waits(Device { whole_device: true, ..ipad6() }, true);
    assert!(!flow.start_lost(false));
}

/// A real run on an iPad Pro 10.5" (2026-12-29): the exploit's own restarts,
/// the patched iBoot, off USB two seconds after m1n1 started, and nothing for
/// 79 minutes until the plug was put in again.
#[test]
fn an_ipad_gone_after_m1n1_started_is_lost_until_it_is_back() {
    let ipad = ipad6();
    let gone = || Event::Detached { id: ipad6().id };
    let mut flow = Flow { state: State::CreateAccount { device: ipad.clone(), account: Account::default(), env: None, erase_approved: false, slow: false }, at: Some((ipad.id.clone(), UsbMode::Dfu)), ..Flow::new() };
    for event in [gone(), seen(ipad6(), UsbMode::PwnedDfu), gone(), seen(ipad6(), UsbMode::Recovery), gone()] {
        flow = step(App::Installer, flow, event).0;
        assert!(!flow.start_lost(false), "{:?}", flow.state);
    }
    assert_eq!(timer(&flow.state).map(|(_, after)| after), Some(std::time::Duration::from_secs(150)), "{:?}", flow.state);
    flow = step(App::Installer, flow, Event::Timeout).0;
    assert!(flow.start_lost(false), "{:?}", flow.state);
    // The same with macOS's prompt open: it is there, and Allow is what it needs.
    assert!(!flow.start_lost(true), "{:?}", flow.state);
    flow = step(App::Installer, flow, seen(ipad6(), UsbMode::Install)).0;
    assert!(!flow.start_lost(false) && matches!(flow.state, State::CreateAccount { .. }), "{:?}", flow.state);
}

/// The installers log every effect with `{:?}` (the run log): a sign-in,
/// its code, iOS's root password and the account formatted so carry none
/// of their secrets.
#[test]
fn secrets_never_show_in_a_formatted_effect_state_or_event() {
    let account = Account { username: "me".into(), password: "hunter2-pass".into(), password_again: "hunter2-pass".into(), pin: "246810".into(), pin_again: "246810".into(), ssh: false, pin_asked: true, none: false };
    let said = [
        format!("{:?}", Effect::SignIn { apple_id: "me@example.com".into(), password: "hunter2-pass".into() }),
        format!("{:?}", Effect::SubmitCode("246810".into())),
        format!("{:?}", Effect::EnterKdfu { id: DeviceId("e".into()), password: Some("hunter2-pass".into()) }),
        format!("{:?}", Effect::StartInstall(account.clone())),
        format!("{:?}", Event::EditSignIn { apple_id: "me@example.com".into(), password: "hunter2-pass".into() }),
        format!("{:?}", Event::EditCode("246810".into())),
        format!("{:?}", Event::EditIosPassword("hunter2-pass".into())),
        format!("{account:#?}"),
    ];
    for said in &said {
        assert!(!said.contains("hunter2") && !said.contains("me@example") && !said.contains("246810"), "{said}");
    }
    assert_eq!(said[0], "SignIn { apple_id: (hidden), password: (hidden) }");
    assert!(said[3].contains("username: \"me\""), "{}", said[3]);
}

// ---- The release, as the flow knows it ----

fn release_of(name: &str) -> ReleaseInfo {
    ReleaseInfo { name: name.into(), version: "3.2".into(), account_user: Some("tablet".into()), account_pin: true, ready: true, ..Default::default() }
}

/// The screens read the release from the flow: the chosen system's, and
/// nothing of the one before once another is chosen.
#[test]
fn the_release_read_is_the_chosen_systems() {
    let (flow, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    assert_eq!(flow.release, None);
    let (flow, e) = step(App::Installer, flow, Event::Release(release_of("Omarchy A")));
    assert!(e.is_empty());
    assert_eq!(flow.release, Some(release_of("Omarchy A")));
    // Another channel, another system: None until its own arrives.
    let (other_channel, _) = step(App::Installer, flow.clone(), Event::SetChannel(Channel::Dev));
    assert_eq!(other_channel.release, None);
    let (flow, _) = step(App::Installer, flow, Event::SelectSystem(1));
    assert_eq!(flow.release, None);
    let (flow, _) = step(App::Installer, flow, Event::Release(release_of("Minimal Alpine")));
    // Continue with what was fetched ahead keeps it.
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::Found { .. }));
    assert_eq!(flow.release.map(|r| r.name), Some("Minimal Alpine".into()));
    // The terminal's one system: read as its root is fetched.
    let (flow, _) = steps(App::Installer, vec![Event::Started, Event::Release(release_of("Omarchy A")), seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert_eq!(flow.release, Some(release_of("Omarchy A")));
    assert!(matches!(flow.state, State::Found { .. }));
}

/// A release for some boards only stops on another board as a system the
/// list rules out does, whichever comes first, the device or the release;
/// one for every board (as all are today) stops nowhere.
#[test]
fn a_release_for_other_boards_stops_at_the_device() {
    let only = |boards: &[&str]| ReleaseInfo { boards: boards.iter().map(|b| (*b).to_owned()).collect(), ..release_of("Android") };
    let stopped = |flow: &Flow| matches!(&flow.state, State::Unsupported { not_for: Some(not_for), .. } if not_for.system == "Android" && not_for.why == "Android 3.2 is for these boards: n41, n42.");
    let device = seen(on(ipad6(), "16.5"), UsbMode::Normal);
    let (flow, _) = steps(App::Installer, vec![Event::Started, device.clone(), Event::Release(only(&["n41", "n42"]))]);
    assert!(stopped(&flow), "{:?}", flow.state);
    let (flow, _) = steps(App::Installer, vec![Event::Started, Event::Release(only(&["n41", "n42"])), device.clone()]);
    assert!(stopped(&flow), "{:?}", flow.state);
    // Found again in another mode: still not for it.
    let (flow, _) = step(App::Installer, flow, dfu(ipad6()));
    assert!(stopped(&flow), "{:?}", flow.state);
    for release in [only(&["j71b"]), only(&[])] {
        let (flow, _) = steps(App::Installer, vec![Event::Started, device.clone(), Event::Release(release)]);
        assert!(matches!(flow.state, State::Found { .. }), "{:?}", flow.state);
    }
    // The launcher installs nothing: a release is none of its business.
    let (flow, _) = steps(App::Launcher, vec![Event::Started, device, Event::Release(only(&["n41"]))]);
    assert!(matches!(flow.state, State::Found { .. }));
}

/// A system without an account: the flow's account says so by itself the
/// moment the form is there and the release is read, whichever comes
/// first, keeps the answer for this computer's way in, and is ready to
/// install without anything typed.
#[test]
fn a_system_without_an_account_fills_the_flows_account_itself() {
    let release = || ReleaseInfo { no_account: true, access: WayIn::Adb, ..release_of("Android") };
    let account = |flow: &Flow| match &flow.state {
        State::CreateAccount { account, .. } => account.clone(),
        other => panic!("{other:?}"),
    };
    let mut flow = Flow { state: create_account(), ..Flow::new() };
    flow.release = Some(release());
    let (flow, _) = step(App::Installer, flow, Event::Timeout);
    assert!(account(&flow).none && account(&flow).valid() && !account(&flow).ssh);
    // The release read while the form is open.
    let (flow, _) = step(App::Installer, Flow { state: create_account(), ..Flow::new() }, Event::Release(release()));
    assert!(account(&flow).none);
    // USB debugging allowed: kept, and nothing typed counts.
    let typed = Account { username: "tablet".into(), password: "typed".into(), ssh: true, ..Account::default() };
    let (flow, _) = step(App::Installer, flow, Event::EditAccount(typed));
    assert_eq!(account(&flow), Account { ssh: true, none: true, ..Account::default() });
    // Any other release: the form is the person's.
    let (flow, _) = step(App::Installer, Flow { state: create_account(), ..Flow::new() }, Event::Release(release_of("Omarchy A")));
    assert!(!account(&flow).none && !account(&flow).valid());
}

/// A system with its own kernel doesn't go into a disk file, which the
/// install's kernel would have to start: the flow stops with the reason.
#[test]
fn a_system_with_its_own_kernel_is_not_for_a_disk_file() {
    let own = ReleaseInfo { own_kernel: true, ..release_of("Android") };
    let device = seen(on(ipad6(), "16.5"), UsbMode::Normal);
    let mut flow = Flow::new();
    flow.disk_install = true;
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Started, device.clone(), Event::Release(own.clone())]);
    assert!(matches!(&flow.state, State::Unsupported { not_for: Some(not_for), .. } if not_for.why == "Android brings its own kernel, which a disk file on this computer can't start. Install it on the device."), "{:?}", flow.state);
    // On the device itself it goes on.
    let (flow, _) = steps(App::Installer, vec![Event::Started, device, Event::Release(own)]);
    assert!(matches!(flow.state, State::Found { .. }), "{:?}", flow.state);
}

fn android() -> ReleaseInfo {
    ReleaseInfo { no_account: true, access: WayIn::Adb, own_kernel: true, ..release_of("Android") }
}

/// The account form on `layout`, as the install system read it.
fn form_on(layout: Layout) -> Flow {
    let s = run(App::Installer, State::start(), vec![dfu(ipad6()), Event::Skip, Event::ConfirmSkip]).0;
    let (s, _) = update(App::Installer, s, Event::EnvReady { layout });
    Flow { state: s, ..Flow::new() }
}

fn account_of(flow: &Flow) -> Account {
    match &flow.state {
        State::CreateAccount { account, .. } | State::ConfirmErase { account, .. } => account.clone(),
        other => panic!("{other:?}"),
    }
}

/// Without an account the erase is still asked, and only Approve approves.
#[test]
fn a_no_account_install_still_asks_for_the_erase() {
    let mut flow = form_on(split_before());
    flow.release = Some(android());
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::Timeout, Event::Continue]);
    assert!(matches!(flow.state, State::ConfirmErase { approved: false, .. }) && !writes(&e), "{:?} {e:?}", flow.state);
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::Continue, Event::EditAccount(Account { none: true, ssh: true, ..Account::default() }), Event::Continue]);
    assert!(matches!(flow.state, State::ConfirmErase { approved: false, .. }) && !writes(&e), "{:?} {e:?}", flow.state);
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::Approve(true), Event::Continue]);
    assert!(matches!(flow.state, State::Installing { .. }), "{:?}", flow.state);
    // (It starts once the files are there; the account it starts with is none.)
    let starts = e.iter().find_map(|e| if let Effect::StartInstall(a) = e { Some(a.clone()) } else { None }).or(flow.start_waiting.clone());
    assert!(starts.is_some_and(|account| account.none), "{e:?}");
}

/// "No account" is the release's, both ways: read for a system that has
/// one, after a system that has none, the account is no longer none, in
/// the form and in what is kept for the device, and nothing installs
/// without it.
#[test]
fn no_account_ends_with_the_release_that_said_it() {
    let mut flow = form_on(installed_layout());
    flow.release = Some(android());
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Timeout]);
    assert!(account_of(&flow).none && flow.answered.as_ref().is_some_and(|(_, account)| account.none));
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Release(release_of("Omarchy A"))]);
    let account = account_of(&flow);
    assert!(!account.none && !account.valid(), "{account:?}");
    assert!(flow.answered.as_ref().is_none_or(|(_, account)| !account.none));
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(!e.iter().any(|e| matches!(e, Effect::StartInstall(_))) && matches!(flow.state, State::CreateAccount { .. }), "{:?} {e:?}", flow.state);
}

/// No frontend can say "none" for a release that has an account.
#[test]
fn a_frontend_cant_say_none_for_a_release_with_an_account() {
    let mut flow = form_on(installed_layout());
    flow.release = Some(release_of("Omarchy A"));
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::EditAccount(Account { none: true, ..Account::default() }), Event::Continue]);
    assert!(!account_of(&flow).none);
    assert!(!e.iter().any(|e| matches!(e, Effect::StartInstall(_))), "{e:?}");
    // Nor without a release read at all.
    let (flow, e) = steps_in(App::Installer, form_on(installed_layout()), vec![Event::EditAccount(Account { none: true, ..Account::default() }), Event::Continue]);
    assert!(!account_of(&flow).none && !e.iter().any(|e| matches!(e, Effect::StartInstall(_))), "{e:?}");
}

/// For a system without an account the flow's account is one thing only,
/// whatever a frontend sends: none, with the answer for this computer's
/// way in. A frontend that compares what it would send with it comes to
/// rest.
#[test]
fn the_account_of_a_no_account_system_is_one_thing_whatever_is_sent() {
    let mut flow = form_on(installed_layout());
    flow.release = Some(android());
    let typed = Account { username: "user".into(), password: "typed".into(), ssh: true, none: true, ..Account::default() };
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::EditAccount(typed)]);
    let held = account_of(&flow);
    assert_eq!(held, Account { ssh: true, none: true, ..Account::default() });
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::EditAccount(held.clone())]);
    assert_eq!(account_of(&flow), held);
}

// ---- What the command line does without asking ----

fn terminal() -> Options {
    Options { wait_for_start: true, ..Options::default() }
}

/// The one event a screen offers, where nothing is to choose: sent by the
/// terminal without a question. Nothing for the window, whose buttons are
/// the person's, and nothing where there is a choice.
#[test]
fn only_what_has_no_choice_goes_unasked() {
    let ipad = || on(ipad6(), "16.5");
    let found = |device: Device, mode| State::Found { device, mode, confirm_skip: false, restart: false };
    let dfu_again = State::DfuAgain { device: ipad(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false };
    let table: Vec<(&str, App, State, Option<Event>)> = vec![
        ("nothing connected", App::Installer, State::Connect, None),
        // Split, skip or erase: the person's.
        ("an iPad in iOS", App::Installer, found(ipad(), UsbMode::Normal), None),
        ("an iPad in DFU mode", App::Installer, found(ipad6(), UsbMode::Dfu), None),
        // Install, or make room first.
        ("an iPad in pwned DFU mode", App::Installer, found(ipad6(), UsbMode::PwnedDfu), None),
        // Its own iOS takes it into kDFU and no helper works on it: the install alone.
        ("the kDFU phone in iOS", App::Installer, found(n42(), UsbMode::Normal), Some(Event::Continue)),
        ("the launcher's device", App::Launcher, found(ipad(), UsbMode::Normal), Some(Event::Continue)),
        // Nothing to continue with.
        ("Linux running", App::Installer, found(ipad6(), UsbMode::Installed), None),
        ("a board's device in plain DFU mode", App::Installer, found(xr(), UsbMode::Dfu), None),
        ("asked to restart", App::Installer, State::Found { device: ipad6(), mode: UsbMode::Dfu, confirm_skip: false, restart: true }, None),
        ("the skip is being confirmed", App::Installer, State::Found { device: ipad(), mode: UsbMode::Normal, confirm_skip: true, restart: false }, None),
        ("the split is done", App::Installer, State::SplitDone { device: ipad(), omarchy_gb: 32 }, Some(Event::Continue)),
        // Start (Enter) is the person's press for the restart.
        ("a round that waits for Start", App::Installer, dfu_again, None),
        ("the split's size", App::Installer, State::ChooseSplit { device: ipad(), layout: fresh(), omarchy_gb: 32, approved: false }, None),
        ("the account", App::Installer, create_account(), None),
        ("the end", App::Installer, State::Starting { device: ipad(), title: "Omarchy A".into() }, None),
    ];
    for (what, app, state, unasked) in table {
        let flow = Flow { state: state.clone(), options: terminal(), ..Flow::new() };
        assert_eq!(flow.unasked(app), unasked, "{what}");
        // The window never sends anything by itself.
        assert_eq!(Flow { state, ..Flow::new() }.unasked(app), None, "{what}, in the window");
    }
    // Not while other devices are on USB, nor while another orchard has the device.
    let done = Flow { state: State::SplitDone { device: ipad(), omarchy_gb: 32 }, options: terminal(), ..Flow::new() };
    let others = vec![Other { name: "iPhone".into(), mode: "ios".into(), held_by: None }];
    assert_eq!(Flow { others, ..done.clone() }.unasked(App::Installer), None);
    assert_eq!(Flow { lock_refused: Some("in use".into()), ..done.clone() }.unasked(App::Installer), None);
    // The one app asks Install or Start first.
    let asks = Flow { one_app: true, state: found(n42(), UsbMode::Normal), options: terminal(), ..Flow::new() };
    assert_eq!(asks.unasked(App::Installer), None);
    // What goes unasked never restarts a device into recovery mode by itself.
    for (app, state) in [(App::Installer, found(n42(), UsbMode::Normal)), (App::Launcher, found(ipad(), UsbMode::Normal)), (App::Installer, done.state.clone())] {
        let flow = Flow { state, options: terminal(), at: Some((ipad6().id, UsbMode::Normal)), ..Flow::new() };
        let event = flow.unasked(app).expect("unasked");
        let (_, effects) = step(app, flow, event);
        assert!(!effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartLinuxIntoRecovery(_))), "{effects:?}");
    }
}

/// What a start still lacks, per waiting state: its files in the order it
/// uses them, and nothing once they are here or where no start runs.
#[test]
fn a_start_says_which_of_its_files_it_waits_for() {
    let ready = |assets: &[Asset]| {
        let mut all = Assets::default();
        for asset in assets {
            all.set(*asset, AssetState::Ready);
        }
        all
    };
    let ipad = || on(ipad6(), "16.5");
    let waits = |state: State, here: &[Asset]| Flow { state, assets: ready(here), ..Flow::new() }.start_waits_for();
    let env = || State::CreateAccount { device: ipad(), account: Account::default(), env: None, erase_approved: false, slow: false };
    // The install system: the tools, Pongo and m1n1, the kernel. Never the
    // root or the firmware, which the write waits for.
    assert_eq!(waits(env(), &[]), Some(Asset::Palera1n));
    assert_eq!(waits(env(), &[Asset::Palera1n]), Some(Asset::Chain));
    assert_eq!(waits(env(), &[Asset::Palera1n, Asset::Chain]), Some(Asset::PlatformLayer));
    assert_eq!(waits(env(), &[Asset::Palera1n, Asset::Chain, Asset::PlatformLayer]), None);
    // One that failed is still lacking.
    let mut flow = Flow { state: env(), assets: ready(&[Asset::Palera1n, Asset::Chain]), ..Flow::new() };
    flow.assets.set(Asset::PlatformLayer, AssetState::Failed(Cause::Network, "gone".into()));
    assert_eq!(flow.start_waits_for(), Some(Asset::PlatformLayer));
    // iPadOS with the helper: the tools and the overlay.
    let ipados = || State::WaitingForIpados { device: ipad(), slow: false };
    assert_eq!(waits(ipados(), &[Asset::Palera1n]), Some(Asset::Overlay));
    assert_eq!(waits(ipados(), &[Asset::Palera1n, Asset::Overlay]), None);
    // The ramdisk route has no overlay.
    let mut with_ramdisk = ipad();
    with_ramdisk.routes.access.insert(0, Access { named: false, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] });
    assert_eq!(waits(State::WaitingForIpados { device: with_ramdisk, slow: false }, &[Asset::Palera1n]), None);
    // The launcher's start.
    assert_eq!(waits(State::Launching { device: ipad() }, &[Asset::Palera1n]), Some(Asset::Chain));
    // No start under way: nothing, whatever is missing.
    for state in [State::Connect, State::Found { device: ipad(), mode: UsbMode::Normal, confirm_skip: false, restart: false }, create_account(), State::Installing { device: ipad(), percent: 0, link: Link::Up, streamed: false, step: None }] {
        let waiting = matches!(state, State::CreateAccount { env: None, .. });
        assert_eq!(waits(state, &[]).is_some(), waiting);
    }
}

/// `orchard resize`: the run only makes room. Any size iPadOS can spare,
/// nothing to skip or erase, and after the split the device restarts into
/// its own system and the run ends.
#[test]
fn a_run_that_only_makes_room_ends_with_the_split() {
    let app = App::Installer;
    let only_room = Options { only_room: true, ..Options::default() };
    let ipad = || on(ipad6(), "16.5");
    assert!(!rules::found(app, &only_room, &ipad(), UsbMode::Normal, false).can_skip);
    assert!(rules::found(app, &Options::default(), &ipad(), UsbMode::Normal, false).can_skip);
    // Below what a system would need: split all the same.
    let flow = Flow { state: State::ChooseSplit { device: ipad(), layout: fresh(), omarchy_gb: 32, approved: false }, options: only_room.clone(), companion: true, ..Flow::new() };
    assert!(!flow.whole_ipad_offered());
    assert!(Flow { options: Options::default(), ..flow.clone() }.whole_ipad_offered());
    let (flow, effects) = steps_in(app, flow, vec![Event::SetOmarchySize(2), Event::Approve(true), Event::Continue]);
    // Nothing of a system is fetched: only the tools that start the device.
    assert_eq!(effects, vec![Effect::Fetch(Asset::Palera1n), Effect::StartSplit { omarchy_gb: 2 }]);
    let (_, at_start) = steps_in(app, Flow { options: only_room.clone(), ..Flow::new() }, vec![Event::Started]);
    assert!(at_start.is_empty(), "{at_start:?}");
    let (flow, _) = step(app, flow, Event::SplitFinished { ok: true });
    assert!(matches!(flow.state, State::SplitDone { .. }), "{:?}", flow.state);
    // The options dialog doesn't change what the program is for.
    let (flow, _) = step(app, flow, Event::SetOptions(Options::default()));
    assert!(flow.options.only_room);
    let (flow, effects) = step(app, flow, Event::Continue);
    assert_eq!(effects, vec![Effect::RestartIpad, Effect::Quit]);
    assert!(matches!(flow.state, State::SplitDone { .. }));
    // An install's split of that size is refused as ever.
    let flow = Flow { state: State::ChooseSplit { device: ipad(), layout: fresh(), omarchy_gb: 32, approved: false }, companion: true, ..Flow::new() };
    let (flow, effects) = steps_in(app, flow, vec![Event::SetOmarchySize(2), Event::Approve(true), Event::Continue]);
    assert!(!effects.iter().any(|e| matches!(e, Effect::StartSplit { .. })) && matches!(flow.state, State::ChooseSplit { .. }), "{effects:?}");
}

/// The terminal asks for the account while the device is still on its way
/// into the install system (kDFU from iOS, the stick's steps, a round into
/// DFU mode): what is typed then is in the form when it opens.
#[test]
fn an_account_typed_while_the_device_is_on_its_way_is_in_the_form_that_opens() {
    let app = App::Installer;
    let typed = |flow: &Flow| matches!(&flow.state, State::CreateAccount { account: a, env: None, .. } if *a == account());
    // The iPhone 5 through kDFU.
    let (flow, _) = steps(app, vec![Event::Started, seen(n42(), UsbMode::Normal), Event::Continue]);
    assert!(matches!(flow.state, State::EnteringKdfu { .. }), "{:?}", flow.state);
    let (flow, effects) = step(app, flow, Event::EditAccount(account()));
    assert!(effects.is_empty() && matches!(flow.state, State::EnteringKdfu { .. }));
    let (flow, _) = steps_in(app, flow, vec![Event::Detached { id: n42().id }, seen(n42(), UsbMode::PwnedDfu)]);
    assert!(typed(&flow), "{:?}", flow.state);
    // The stick: typed on its steps, before USB shows it.
    let (flow, _) = steps_from(with_tank(), vec![Event::DownloadSteps("tank".into()), Event::EditAccount(account())]);
    assert!(matches!(flow.state, State::DownloadSteps { .. }));
    let (flow, _) = step(app, flow, seen(tank_seen(), UsbMode::PwnedDfu));
    assert!(typed(&flow), "{:?}", flow.state);
    // A round into DFU mode for the install.
    let round = State::DfuAgain { device: ipad6(), why: Again::Install, seen: Some(UsbMode::Recovery), recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, _) = steps_in(app, Flow { state: round, ..Flow::new() }, vec![Event::EditAccount(account()), dfu(ipad6())]);
    assert!(typed(&flow), "{:?}", flow.state);
    // Another device's form opens empty, and nothing is kept with no device.
    let (flow, _) = steps(app, vec![Event::Started, Event::EditAccount(account())]);
    assert_eq!(flow.answered, None);
    let round = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, _) = steps_in(app, Flow { state: round, answered: Some((ipad7(), account())), ..Flow::new() }, vec![dfu(ipad6())]);
    assert!(matches!(&flow.state, State::CreateAccount { account: a, .. } if *a == Account::default()));
}

// ---- A start that got stuck, as the flow says it ----

/// The plug is asked for by the flow itself: the start should long be
/// there, and the device has been off USB for a while (between two tries
/// of the exploit it is gone for a moment, and must not be touched).
/// As `a_start_that_never_came_back_is_lost`, with the runtime's events.
#[test]
fn a_start_that_never_came_back_is_stuck_once_it_was_away_long() {
    let app = App::Installer;
    let waits = |device: Device| State::CreateAccount { device, account: Account::default(), env: None, erase_approved: false, slow: false };
    let flow = Flow { state: waits(ipad6()), at: Some((ipad6().id, UsbMode::Dfu)), ..Flow::new() };
    // On USB: no clock runs.
    assert_eq!(flow.away_timer(), None);
    let (flow, _) = step(app, flow, Event::Detached { id: ipad6().id });
    assert_eq!(flow.away_timer(), Some(AWAY_LONG));
    assert_eq!(AWAY_LONG, std::time::Duration::from_secs(20));
    // Away long, but the start isn't slow yet: nothing is asked.
    let (flow, _) = step(app, flow, Event::AwayLong);
    assert!(flow.away_long && flow.away_timer().is_none());
    assert_eq!(flow.stuck(), None);
    let (slow, _) = step(app, flow.clone(), Event::Timeout);
    assert_eq!(slow.stuck(), Some(Stuck::Plug));
    // Slow, but back for a moment: the clock starts anew.
    let (back, _) = step(app, slow.clone(), seen(ipad6(), UsbMode::PwnedDfu));
    assert!(!back.away_long && back.stuck().is_none());
    let (gone, _) = step(app, back, Event::Detached { id: ipad6().id });
    assert_eq!((gone.stuck(), gone.away_timer()), (None, Some(AWAY_LONG)));
    let (gone, _) = step(app, gone, Event::AwayLong);
    assert_eq!(gone.stuck(), Some(Stuck::Plug));
    // Never where the cable is the device's power.
    let stick = Flow { state: State::CreateAccount { device: Device { whole_device: true, ..ipad6() }, account: Account::default(), env: None, erase_approved: false, slow: true }, away_long: true, ..Flow::new() };
    assert_eq!(stick.stuck(), None);
    // The start over (it failed, the install system came): no longer away.
    let (failed, _) = step(app, slow.clone(), Event::ChainFailed("gone".into()));
    assert!(!failed.away_long && failed.away_timer().is_none());
    let (up, _) = step(app, slow, seen(ipad6(), UsbMode::Install));
    assert!(!up.away_long && up.stuck().is_none());
    // A clock that fires late, with the device back, says nothing.
    let (late, _) = step(app, up, Event::AwayLong);
    assert!(!late.away_long);
}

/// As `an_ipad_gone_after_m1n1_started_is_lost_until_it_is_back`, with what
/// macOS holds back coming as an event: it is there, and Allow is what it
/// needs.
#[test]
fn a_device_macos_holds_back_needs_allow_not_the_plug() {
    let app = App::Installer;
    let gone = || Event::Detached { id: ipad6().id };
    let mut flow = Flow { state: State::CreateAccount { device: ipad6(), account: Account::default(), env: None, erase_approved: false, slow: false }, at: Some((ipad6().id, UsbMode::Dfu)), ..Flow::new() };
    for event in [gone(), seen(ipad6(), UsbMode::PwnedDfu), gone(), seen(ipad6(), UsbMode::Recovery), gone(), Event::AwayLong] {
        flow = step(app, flow, event).0;
        assert_eq!(flow.stuck(), None, "{:?}", flow.state);
    }
    flow = step(app, flow, Event::Timeout).0;
    assert_eq!(flow.stuck(), Some(Stuck::Plug));
    flow = step(app, flow, Event::HeldBack(true)).0;
    assert!(flow.held_back);
    assert_eq!(flow.stuck(), Some(Stuck::Allow));
    // Allowed: the install system shows up.
    flow = steps_in(app, flow, vec![Event::HeldBack(false), seen(ipad6(), UsbMode::Install)]).0;
    assert!(!flow.held_back && flow.stuck().is_none() && matches!(flow.state, State::CreateAccount { .. }), "{:?}", flow.state);
    // What the frontends asked so far still answers the same.
    let lost = Flow { state: State::CreateAccount { device: ipad6(), account: Account::default(), env: None, erase_approved: false, slow: true }, held_back: true, ..Flow::new() };
    assert!(lost.start_lost(false) && !lost.start_lost(true));
}

/// What a start says for the person to know is kept while its log is, and
/// only a start under way has anything to say.
#[test]
fn a_note_of_the_start_goes_with_its_log() {
    let app = App::Installer;
    let note = "The ramdisk is iOS 15.8.8, installed is 15.3.1.";
    let flow = Flow { state: State::WaitingForIpados { device: ipad6(), slow: false }, ..Flow::new() };
    let (flow, effects) = steps_in(app, flow, vec![Event::StartLog("the ramdisk".into(), vec!["12:00:00  Sending the ramdisk".into()]), Event::StartNote(note.into())]);
    assert!(effects.is_empty());
    assert_eq!(flow.start_note.as_deref(), Some(note));
    // Slow, off USB: the same start.
    let (flow, _) = steps_in(app, flow, vec![Event::Timeout, Event::Detached { id: ipad6().id }]);
    assert_eq!(flow.start_note.as_deref(), Some(note));
    assert!(!flow.start_log.is_empty());
    // The helper answers: the split's screen, without the start's log and note.
    let (split, _) = step(app, flow.clone(), Event::IpadosReady { layout: fresh() });
    assert!(matches!(split.state, State::ChooseSplit { .. }));
    assert!(split.start_log.is_empty() && split.start_note.is_none());
    let (failed, _) = step(app, flow, Event::ChainFailed("the ramdisk did not answer on USB".into()));
    assert!(failed.start_log.is_empty() && failed.start_note.is_none());
    // No start under way: nothing to note.
    let (found, _) = steps(app, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::StartNote(note.into())]);
    assert_eq!(found.start_note, None);
}

// ---- The terminal's system, asked in the flow ----

/// The terminal that asks for the system: no one app, the list read.
fn asking(events: Vec<Event>) -> (Flow, Vec<Effect>) {
    steps_in(App::Installer, Flow { asks_system: true, ..Flow::new() }, [Event::Started, Event::Systems(systems())].into_iter().chain(events).collect())
}

/// The terminal that names its system (`orchard install NAME`).
fn naming(id: &str, flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    steps_in(App::Installer, Flow { only_system: Some(id.into()), ..flow }, [Event::Started].into_iter().chain(events).collect())
}

fn two_channels() -> Vec<System> {
    systems()
}

#[test]
fn the_terminal_chooses_the_system_once_the_device_is_known() {
    // The list is read from the start; nothing of a system before one is chosen.
    let (flow, e) = steps_in(App::Installer, Flow { asks_system: true, ..Flow::new() }, vec![Event::Started]);
    assert_eq!(e, vec![Effect::FetchSystems]);
    assert!(flow.system_open());
    // The device: "Choose a system" at once, with no Install or Start
    // before it and no Found: running the command was that choice.
    let (flow, _) = asking(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(matches!(flow.state, State::ChooseSystem { mode: UsbMode::Normal, selected: 0, channel: Channel::Stable, .. }), "{:?}", flow.state);
    assert_eq!(view_flow(App::Installer, &flow).1, ScreenKind::ChooseSystem);
    assert!(!flow.asks_install_or_start());
    // The board's files come while the person chooses.
    assert_eq!(*flow.assets.get(Asset::PlatformLayer), AssetState::Fetching);
    // Chosen: Found as the installer's, and it is never asked again.
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::SetChannel(Channel::Dev), Event::Continue]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }), "{:?}", flow.state);
    assert_eq!(flow.system, Some(Chosen { id: "omarchy-a".into(), channel: Channel::Dev }));
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Dev })));
    assert!(flow.system_chosen && !flow.system_open());
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Detached { id: ipad6().id }, seen(ipad6(), UsbMode::Recovery)]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Recovery, .. }), "{:?}", flow.state);
    // The device before the list: the list's screen waits for it.
    let (flow, _) = steps_in(App::Installer, Flow { asks_system: true, ..Flow::new() }, vec![Event::Started, dfu(ipad6())]);
    assert!(matches!(flow.state, State::ChooseSystem { .. }) && flow.systems.is_empty(), "{:?}", flow.state);
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.is_empty() && matches!(flow.state, State::ChooseSystem { .. }), "nothing to continue with yet");
    let (flow, e) = step(App::Installer, flow, Event::Systems(systems()));
    assert!(matches!(flow.state, State::ChooseSystem { selected: 0, channel: Channel::Stable, .. }), "{:?}", flow.state);
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable })));
    // A device nothing supports is said so, with no list.
    let (flow, _) = asking(vec![seen(ipad8(), UsbMode::Normal)]);
    assert!(matches!(flow.state, State::Unsupported { not_for: None, .. }), "{:?}", flow.state);
    // The launcher's device is not asked; "Install a system" from its
    // screens opens the list.
    let launcher = Flow { asks_system: true, ..Flow::new() };
    let (flow, _) = steps_in(App::Launcher, launcher, vec![Event::Started, Event::Systems(systems()), dfu(ipad6())]);
    assert!(matches!(flow.state, State::Found { .. }), "{:?}", flow.state);
    let (flow, _) = steps_in(App::Launcher, flow, vec![Event::Continue, Event::EntriesListed(vec![]), Event::Install]);
    assert!(matches!(flow.state, State::ChooseSystem { .. }), "{:?}", flow.state);
    assert_eq!(flow.app, Some(App::Installer));
}

#[test]
fn the_first_system_downloads_while_the_list_is_up_also_before_a_device() {
    let (flow, _) = steps_in(App::Installer, Flow { asks_system: true, ..Flow::new() }, vec![Event::Started]);
    let (flow, e) = step(App::Installer, flow, Event::Systems(systems()));
    assert_eq!(e, vec![Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable }), Effect::Fetch(Asset::RootImage)]);
    assert!(matches!(flow.state, State::Connect));
    assert!(flow.system_open(), "fetched ahead, not chosen");
    // The device: its list opens on that system, and nothing is fetched twice.
    let (flow, e) = step(App::Installer, flow, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert!(matches!(flow.state, State::ChooseSystem { selected: 0, channel: Channel::Stable, .. }), "{:?}", flow.state);
    assert!(!fetches(&e).contains(&Asset::RootImage) && !e.iter().any(|e| matches!(e, Effect::UseSystem(_))), "{e:?}");
    assert!(fetches(&e).contains(&Asset::KernelPackage), "the board's, of that system");
    // A --channel given is the one fetched ahead.
    let (_, e) = steps_in(App::Installer, Flow { asks_system: true, channel: Some(Channel::Dev), ..Flow::new() }, vec![Event::Started, Event::Systems(systems())]);
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Dev })), "{e:?}");
    // The first system every board can take: not one a 32-bit device couldn't.
    let (flow, e) = steps_in(App::Installer, Flow { asks_system: true, ..Flow::new() }, vec![Event::Started, Event::Systems(vec![fedora(), systems().remove(1)])]);
    assert_eq!(e[1..], [Effect::UseSystem(Chosen { id: "minimal-linux".into(), channel: Channel::Stable }), Effect::Fetch(Asset::RootImage)]);
    // The 64-bit iPad's list still opens on its first row, and fetches that.
    let (flow, e) = step(App::Installer, flow, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert!(matches!(flow.state, State::ChooseSystem { selected: 1, .. }), "the one fetched ahead stays selected: {:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(_))));
}

/// As `selecting_another_system_fetches_its_first_channel_ahead`, on the terminal.
#[test]
fn another_row_replaces_the_download() {
    let (flow, _) = asking(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    let (flow, e) = step(App::Installer, flow, Event::SelectSystem(1));
    assert_eq!(e.first(), Some(&Effect::UseSystem(Chosen { id: "minimal-linux".into(), channel: Channel::Stable })));
    assert_eq!(fetches(&e), [Asset::RootImage, Asset::KernelPackage]);
    assert!(matches!(flow.state, State::ChooseSystem { selected: 1, .. }));
    // Back on the first row: that one's again.
    let (flow, e) = step(App::Installer, flow, Event::SelectSystem(0));
    assert_eq!(e.first(), Some(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable })));
    // Continue takes what is fetched ahead as it is.
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.is_empty() && matches!(flow.state, State::Found { .. }), "{e:?}");
}

#[test]
fn a_named_system_is_taken_as_the_list_comes_in() {
    // One channel: nothing to ask. Also for a program that asks.
    for asks_system in [false, true] {
        let (flow, e) = naming("minimal-linux", Flow { asks_system, ..Flow::new() }, vec![]);
        assert_eq!(e, vec![Effect::FetchSystems]);
        assert!(flow.assets.held && flow.system_open());
        let (flow, e) = step(App::Installer, flow, Event::Systems(systems()));
        assert_eq!(e, vec![Effect::UseSystem(Chosen { id: "minimal-linux".into(), channel: Channel::Stable }), Effect::Fetch(Asset::RootImage)]);
        assert_eq!(flow.systems.len(), 1);
        assert!(flow.system_chosen);
        // The device is found as ever: no list.
        let (flow, _) = step(App::Installer, flow, seen(on(ipad6(), "16.5"), UsbMode::Normal));
        assert!(matches!(flow.state, State::Found { .. }), "{:?}", flow.state);
    }
    // A program that doesn't ask takes the first channel of several (as
    // the command line did), or the one it names.
    let (flow, _) = naming("omarchy-a", Flow::new(), vec![Event::Systems(two_channels())]);
    assert_eq!(flow.system, Some(Chosen { id: "omarchy-a".into(), channel: Channel::Stable }));
    assert!(flow.system_chosen);
    let (flow, _) = naming("omarchy-a", Flow { channel: Some(Channel::Dev), asks_system: true, ..Flow::new() }, vec![Event::Systems(two_channels())]);
    assert_eq!(flow.system, Some(Chosen { id: "omarchy-a".into(), channel: Channel::Dev }));
    assert!(flow.system_chosen);
    // The device before the list: it waits on the list's screen, where
    // nothing can be done with it, and goes on by itself.
    let (flow, e) = naming("minimal-linux", Flow::new(), vec![dfu(ipad6())]);
    assert!(matches!(flow.state, State::ChooseSystem { .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_) | Effect::BootIpadosWithOverlay(_))));
    let (flow, e) = step(App::Installer, flow, Event::Systems(systems()));
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", flow.state);
    assert_eq!(fetches(&e), [Asset::RootImage, Asset::KernelPackage]);
    // The install system found running before the list: what it said is
    // kept, and the account form follows the list.
    let (flow, _) = naming("minimal-linux", Flow::new(), vec![seen(ipad6(), UsbMode::Install), Event::EnvReady { layout: installed_layout() }]);
    assert!(matches!(flow.state, State::ChooseSystem { mode: UsbMode::Install, .. }), "{:?}", flow.state);
    let (flow, _) = step(App::Installer, flow, Event::Systems(systems()));
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
    // One the device can't take stops there, as it did.
    let (flow, _) = naming("fedora", Flow::new(), vec![seen(n42(), UsbMode::Normal), Event::Systems(vec![fedora()])]);
    assert_eq!(flow.state, State::Unsupported { device: n42(), not_for: Some(NotFor { system: "Fedora Remix".into(), why: FEDORA_WHY.into() }) });
    let (flow, e) = naming("fedora", Flow::new(), vec![Event::Systems(vec![fedora()])]);
    assert!(!fetches(&e).contains(&Asset::RootImage), "its root waits for the board");
    let (flow, e) = step(App::Installer, flow, seen(n42(), UsbMode::Normal));
    assert!(matches!(flow.state, State::Unsupported { not_for: Some(_), .. }) && fetches(&e).is_empty(), "{e:?}");
    // One the list doesn't have, or a channel it doesn't have: said, with
    // what there is, and nothing is taken.
    let (flow, e) = naming("nothing", Flow::new(), vec![Event::Systems(systems())]);
    assert_eq!(flow.systems_problem.as_deref(), Some("orchard lists no system nothing (it lists omarchy-a, minimal-linux)"));
    assert!(flow.system.is_none() && e == vec![Effect::FetchSystems]);
    let edge = Channel::new("nightly", true).unwrap();
    let (flow, _) = naming("minimal-linux", Flow { channel: Some(edge), ..Flow::new() }, vec![Event::Systems(systems())]);
    assert_eq!(flow.systems_problem.as_deref(), Some("Minimal Alpine has no nightly channel"));
    assert!(flow.system.is_none() && !flow.system_chosen);
}

#[test]
fn a_named_system_with_two_channels_asks_only_the_version() {
    let (flow, e) = naming("omarchy-a", Flow { asks_system: true, ..Flow::new() }, vec![Event::Systems(two_channels())]);
    // Its first channel is fetched ahead; the version is still to be asked.
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Stable })));
    assert!(flow.system_open());
    let (flow, _) = step(App::Installer, flow, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert!(matches!(flow.state, State::ChooseSystem { selected: 0, channel: Channel::Stable, .. }), "{:?}", flow.state);
    assert_eq!(flow.systems.len(), 1, "the list shows only it");
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::SetChannel(Channel::Dev), Event::Continue]);
    assert!(e.contains(&Effect::UseSystem(Chosen { id: "omarchy-a".into(), channel: Channel::Dev })));
    assert!(matches!(flow.state, State::Found { .. }) && flow.system_chosen, "{:?}", flow.state);
    // The device there before the list: the same question once it is read.
    let (flow, _) = naming("omarchy-a", Flow { asks_system: true, ..Flow::new() }, vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Systems(two_channels())]);
    assert!(matches!(flow.state, State::ChooseSystem { selected: 0, channel: Channel::Stable, .. }), "{:?}", flow.state);
    assert!(flow.system_open());
}

/// "Choose a system" stays up whatever its device does, and Continue finds
/// the device where it is then. (It kept the mode it was opened with: a
/// device that left or changed mode meanwhile was found in the old one.)
#[test]
fn the_list_follows_the_device() {
    let app = App::Installer;
    let (flow, _) = asking(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    // Off USB: the list stays; Continue has nothing to go on with but the
    // choice, which is kept for when the device is back.
    let (gone, _) = step(app, flow.clone(), Event::Detached { id: ipad6().id });
    assert!(matches!(gone.state, State::ChooseSystem { .. }), "{:?}", gone.state);
    let (connect, _) = step(app, gone.clone(), Event::Continue);
    assert!(matches!(connect.state, State::Connect), "{:?}", connect.state);
    assert!(connect.system_chosen && connect.system.is_some());
    let (back, _) = step(app, connect, seen(on(ipad6(), "16.5"), UsbMode::Normal));
    assert!(matches!(back.state, State::Found { .. }), "not asked twice: {:?}", back.state);
    // Back in DFU mode while the list is up: found there.
    let (in_dfu, _) = step(app, gone, dfu(ipad6()));
    assert!(matches!(in_dfu.state, State::ChooseSystem { mode: UsbMode::Dfu, .. }), "{:?}", in_dfu.state);
    let (found, _) = step(app, in_dfu, Event::Continue);
    assert!(matches!(&found.state, State::Found { mode: UsbMode::Dfu, device, .. } if device.os == OsVersion::Exact(v("16.5"))), "what iOS said is kept: {:?}", found.state);
    // A second device: one is picked (or unplugged) first, then the list again.
    let (several, _) = step(app, flow.clone(), seen(ipad7(), UsbMode::Normal));
    assert!(matches!(&several.state, State::Several { devices } if devices.len() == 2), "{:?}", several.state);
    let (again, e) = step(app, several, Event::Detached { id: ipad7().id });
    assert!(matches!(again.state, State::ChooseSystem { selected: 0, .. }), "{:?}", again.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(_))), "what was fetched ahead is still that system's");
    // The one app's list follows its device's mode too, and stays the
    // window's own while another device is plugged in.
    let (window, _) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Install]);
    let (window, _) = steps_from(window, vec![Event::Detached { id: ipad6().id }, dfu(ipad6())]);
    assert!(matches!(window.state, State::ChooseSystem { mode: UsbMode::Dfu, .. }), "{:?}", window.state);
    let (other, _) = step(app, window.clone(), seen(ipad7(), UsbMode::Normal));
    assert!(matches!(other.state, State::ChooseSystem { .. }), "{:?}", other.state);
    let (found, _) = step(app, window, Event::Continue);
    assert!(matches!(found.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", found.state);
}

/// What the one app does is what it did: it asks Install or Start first,
/// reads the list at its start and holds a system's files back until one
/// is chosen; and a program that neither asks nor names (a release given)
/// reads no list at all.
#[test]
fn nothing_changes_for_the_one_app() {
    let (flow, e) = one_app(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(matches!(flow.state, State::Found { .. }) && flow.asks_install_or_start(), "{:?}", flow.state);
    assert!(!flow.system_open() && flow.system.is_none());
    assert!(!e.iter().any(|e| matches!(e, Effect::UseSystem(_))), "nothing fetched ahead before Install");
    let (flow, _) = step(App::Installer, flow, Event::Install);
    assert!(matches!(flow.state, State::ChooseSystem { .. }));
    // A link's system: taken as the list comes in, Found offers Continue.
    let linked = Flow { one_app: true, only_system: Some("omarchy-a".into()), channel: None, ..Flow::new() };
    let (linked, _) = steps_from(linked, vec![Event::Started, Event::Systems(systems()), seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(matches!(linked.state, State::Found { .. }) && !linked.system_chosen, "{:?}", linked.state);
    let (old, e) = steps(App::Installer, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(!e.contains(&Effect::FetchSystems) && matches!(old.state, State::Found { .. }));
    assert!(!old.system_open());
}

// ---- One device of several, and the devices beside it ----

fn beside_ipad() -> Vec<Other> {
    vec![Other { name: "iPad (6th generation)".into(), mode: "dfu".into(), held_by: None }, iphone()]
}

#[test]
fn one_of_several_is_picked_and_the_others_stay_plugged_in() {
    let app = App::Installer;
    let listed = vec![Other { name: "iPad (6th generation)".into(), mode: "ipados".into(), held_by: None }, Other { name: "iPad (7th generation)".into(), mode: "dfu".into(), held_by: None }];
    let (flow, _) = steps(app, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal), dfu(ipad7()), Event::Others(listed.clone())]);
    assert!(matches!(&flow.state, State::Several { devices } if devices.len() == 2), "{:?}", flow.state);
    assert!(flow.refusing());
    // One that isn't among them picks nothing.
    let (flow, e) = step(app, flow, Event::ChooseDevice(ipad8().id));
    assert!(e.is_empty() && matches!(flow.state, State::Several { .. }) && flow.chosen.is_none());
    // The second: found in its mode, with its board's files on their way,
    // and nothing in the way of going on.
    let (flow, e) = step(app, flow, Event::ChooseDevice(ipad7().id));
    assert!(matches!(&flow.state, State::Found { device, mode: UsbMode::Dfu, .. } if device.id == ipad7().id), "{:?}", flow.state);
    assert_eq!(flow.chosen, Some(ipad7().id));
    assert_eq!(flow.ctx().at, Some(UsbMode::Dfu));
    assert!(e.is_empty() && *flow.assets.get(Asset::PlatformLayer) == AssetState::Fetching, "its board's files are on their way: {e:?}");
    assert!(flow.others.is_empty() && flow.beside == listed);
    assert!(!flow.refusing() && flow.in_the_way().is_empty());
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Found);
    // Skipped: its install system starts by iBSS, with the other still there.
    let (flow, e) = steps_in(app, flow, vec![Event::Beside(listed), Event::Skip, Event::ConfirmSkip]);
    assert!(e.contains(&Effect::BootInstallEnv(ipad7().id)), "{e:?}");
    assert!(!flow.refusing());
    // Nothing to pick anywhere else.
    let (flow, e) = step(app, flow, Event::ChooseDevice(ipad6().id));
    assert!(e.is_empty() && matches!(flow.state, State::CreateAccount { .. }));
    assert_eq!(flow.chosen, Some(ipad7().id));
    // On the terminal the system comes after the device is picked.
    let (flow, _) = asking(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), dfu(ipad7()), Event::ChooseDevice(ipad6().id)]);
    assert!(matches!(&flow.state, State::ChooseSystem { device, .. } if device.id == ipad6().id), "{:?}", flow.state);
}

/// A run for one device, named or chosen, with others plugged in: they are
/// in the way of the tools that take the first device they find (palera1n
/// and checkra1n as boot routes, palera1n's and the ramdisk's start of the
/// helper), from the round into DFU mode on, and never of the ibss route.
#[test]
fn devices_beside_it_refuse_palera1n_and_not_ibss() {
    let app = App::Installer;
    let round = |why| State::DfuAgain { device: ipad6(), why, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let with = |state: State, start: Option<Start>, helper: Option<Helper>| {
        let mut flow = Flow { state, beside: beside_ipad(), ..Flow::new() };
        flow.options.start = start;
        flow.options.helper = helper;
        flow
    };
    // The install system's start: iBSS (the iPad's default) is addressed.
    for (start, refuses) in [(None, false), (Some(Start::Ibss), false), (Some(Start::Palera1n), true), (Some(Start::Checkra1n), true)] {
        for state in [round(Again::Install), round(Again::Retry), State::CreateAccount { device: ipad6(), account: Account::default(), env: None, erase_approved: false, slow: false }] {
            let flow = with(state, start, None);
            assert_eq!(flow.refusing(), refuses, "{start:?} in {:?}", flow.state);
            assert_eq!(flow.in_the_way().len(), if refuses { 2 } else { 0 });
        }
        assert_eq!(with(State::Launching { device: ipad6() }, start, None).refusing(), refuses, "the launcher, {start:?}");
    }
    // The helper's start: palera1n's and the ramdisk's take any device,
    // checkra1n's waits by itself, an app is put on the device by its name.
    let ipad = || {
        let mut d = on(ipad6(), "16.5");
        d.routes.access.push(Access { named: true, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] });
        d.routes.access[2].versions = vec![(v("12.0"), None)];
        d
    };
    let prepare = || State::DfuAgain { device: ipad(), why: Again::Prepare, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    for (helper, refuses) in [(Helper::Palera1n, true), (Helper::Ramdisk, true), (Helper::Checkra1n, false), (Helper::Dopamine, false)] {
        assert_eq!(with(prepare(), Some(Start::Ibss), Some(helper)).refusing(), refuses, "{helper:?}");
        if helper != Helper::Dopamine {
            assert_eq!(with(State::WaitingForIpados { device: ipad(), slow: false }, Some(Start::Ibss), Some(helper)).refusing(), refuses, "{helper:?}, starting");
        }
    }
    // Not before the round: nothing of theirs runs on Found, and the
    // questions there are answered with the others plugged in.
    for state in [State::Connect, State::Found { device: ipad(), mode: UsbMode::Normal, confirm_skip: false, restart: false }, State::SplitDone { device: ipad(), omarchy_gb: 32 }] {
        assert!(!with(state, Some(Start::Palera1n), Some(Helper::Palera1n)).refusing());
    }
    // Continue on Found goes into the round, and stops there.
    let found = with(State::Found { device: ipad(), mode: UsbMode::Recovery, confirm_skip: false, restart: false }, None, Some(Helper::Palera1n));
    let (flow, _) = step(app, Flow { at: Some((ipad6().id, UsbMode::Recovery)), ..found }, Event::Continue);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Prepare, .. }) && flow.refusing(), "{:?}", flow.state);
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Several);
    // A guided run behind that screen never restarts the device: Start does nothing.
    let (flow, e) = step(app, flow, Event::Continue);
    assert!(e.is_empty() && matches!(&flow.state, State::DfuAgain { recovery: Some(run), .. } if !run.phase.running()), "{:?}", flow.state);
    // They are gone: on with it.
    let (flow, _) = step(app, flow, Event::Beside(Vec::new()));
    assert!(!flow.refusing());
    let (flow, _) = step(app, flow, Event::Continue);
    assert!(matches!(&flow.state, State::DfuAgain { recovery: Some(run), .. } if run.phase.running()), "{:?}", flow.state);
    // One that comes while the run counts down, before its restart: back to Start.
    let (flow, _) = step(app, flow, Event::Beside(beside_ipad()));
    assert!(matches!(&flow.state, State::DfuAgain { recovery: Some(run), .. } if !run.phase.running()), "{:?}", flow.state);
    // With the ibss route's install the same run goes on untouched.
    let install = with(State::DfuAgain { device: ipad6(), why: Again::Install, seen: Some(UsbMode::Recovery), recovery: Some(recovery::Run { device: ipad6(), phase: recovery::Phase::GetReady }), again: false, awaits_start: false, by_hand: false, started: false }, None, None);
    let (flow, _) = step(app, Flow { beside: Vec::new(), ..install }, Event::Beside(beside_ipad()));
    assert!(matches!(&flow.state, State::DfuAgain { recovery: Some(run), .. } if run.phase.running()), "{:?}", flow.state);
}

/// As `another_device_holds_the_start_until_it_is_gone`, for a device that
/// was named or chosen: the others are beside it.
#[test]
fn a_held_start_goes_when_they_are_gone() {
    let app = App::Installer;
    let mut flow = Flow::new();
    flow.options.start = Some(Start::Palera1n);
    flow.state = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, _) = step(app, flow, Event::Beside(beside_ipad()));
    assert!(flow.refusing());
    assert_eq!(view_flow(app, &flow).1, ScreenKind::Several);
    assert_eq!(flow.in_the_way(), beside_ipad());
    // The iPad arrives in DFU: the install system's start waits.
    let (flow, effects) = step(app, flow, dfu(ipad6()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{effects:?}");
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && flow.refusing());
    assert_eq!(flow.held.len(), 1);
    // Fewer, not none: it still waits.
    let (flow, effects) = step(app, flow, Event::Beside(vec![iphone()]));
    assert!(effects.is_empty() && flow.held.len() == 1 && flow.refusing(), "{effects:?}");
    // The iPhone is unplugged: the start goes.
    let (flow, effects) = step(app, flow, Event::Beside(Vec::new()));
    assert!(effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{effects:?}");
    assert!(!flow.refusing() && flow.held.is_empty());
    // By the ibss route nothing waits at all.
    let mut flow = Flow::new();
    flow.state = State::DfuAgain { device: ipad6(), why: Again::Install, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, effects) = steps_in(app, flow, vec![Event::Beside(beside_ipad()), dfu(ipad6())]);
    assert!(effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{effects:?}");
    assert!(!flow.refusing() && flow.held.is_empty());
    // The helper's start is held the same way, and released.
    let mut flow = Flow::new();
    flow.options.helper = Some(Helper::Palera1n);
    flow.state = State::DfuAgain { device: on(ipad6(), "16.5"), why: Again::Prepare, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false };
    let (flow, effects) = steps_in(app, flow, vec![Event::Beside(beside_ipad()), dfu(ipad6()), Event::AssetReady(Asset::Palera1n), Event::AssetReady(Asset::Overlay)]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }) && flow.refusing(), "{:?}", flow.state);
    assert!(!effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))), "{effects:?}");
    let (flow, effects) = step(app, flow, Event::Beside(Vec::new()));
    assert!(effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))), "{effects:?}");
    assert!(!flow.refusing());
}

// ---- The buttons alone, counted down ----

/// The round's by-hand steps on the command line: Start (Enter) begins a
/// countdown through them, one timer a row; DFU mode ends it as it ends
/// the round, and the last row waited in vain is a try that didn't work.
#[test]
fn the_buttons_alone_count_down_in_the_flow() {
    use recovery::{hand_rows, Hand, Part, GET_READY, LATE};
    let app = App::Installer;
    let secs = std::time::Duration::from_secs;
    // The list: Start and "Get ready" before the buttons' steps, each lit
    // for what it says, the last waiting for DFU mode.
    let rows = hand_rows(Sequence::HomePower);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0], (vec![Part::Start], secs(0)));
    assert_eq!(rows[1], (vec![Part::Text("Get ready")], GET_READY));
    assert_eq!(rows.iter().map(|(_, time)| time.as_secs()).collect::<Vec<_>>(), [0, 3, 10, 10, 0]);
    // A row that names no time is lit for 3 s.
    assert_eq!(hand_rows(Sequence::VolumeSequence).iter().map(|(_, time)| time.as_secs()).collect::<Vec<_>>(), [0, 3, 3, 10, 5, 10, 0]);
    // The power cord's steps have nothing to start.
    assert_eq!(hand_rows(Sequence::Cable).len(), recovery::power_cord_rows().len());
    assert!(hand_rows(Sequence::Cable).iter().all(|(parts, time)| time.is_zero() && !parts.contains(&Part::Start)));

    let ipad = on(ipad6(), "16.5");
    let by_hand = |options: Options| {
        let flow = Flow { options, ..Flow::new() };
        let (flow, _) = steps_in(app, flow, vec![seen(ipad.clone(), UsbMode::Normal), Event::Skip, Event::ConfirmSkip]);
        // "Buttons only" on "How to enter DFU mode".
        let chosen = Options { skip_recovery: true, ..flow.options.clone() };
        steps_in(app, flow, vec![Event::SetOptions(chosen), Event::Continue])
    };
    let (flow, e) = by_hand(terminal());
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, by_hand: true, recovery: None, .. }), "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{e:?}");
    assert!(flow.hand.is_none() && flow.hand_waits() && flow.timer().is_none());
    // Start: through the rows, each with its own timer.
    let (mut flow, e) = step(app, flow, Event::Continue);
    assert!(e.is_empty());
    let mut timers = Vec::new();
    for row in 1..=4 {
        assert_eq!(flow.hand, Some(Hand { row, again: false }));
        assert!(!flow.hand_waits());
        timers.push(flow.timer().expect("a timer"));
        // Enter meanwhile changes nothing; the device going off USB neither.
        flow = steps_in(app, flow, vec![Event::Continue, Event::Detached { id: ipad.id.clone() }]).0;
        assert_eq!(flow.hand, Some(Hand { row, again: false }));
        if row < 4 {
            flow = step(app, flow, Event::Timeout).0;
        }
    }
    assert_eq!(timers, [("hand-1", GET_READY), ("hand-2", secs(10)), ("hand-3", secs(10)), ("hand-4", LATE)]);
    assert_eq!(Hand { row: 2, again: false }.countdown(Sequence::HomePower, 2.5), Some((7.5, 0.25)));
    assert_eq!(Hand { row: 4, again: false }.countdown(Sequence::HomePower, 2.5), None, "the last row waits");
    // DFU mode while the last row is lit: the round's end, and the run's.
    let (reached, e) = step(app, flow.clone(), dfu(ipad6()));
    assert!(matches!(reached.state, State::CreateAccount { env: None, .. }) && reached.hand.is_none(), "{:?}", reached.state);
    assert!(e.contains(&Effect::BootInstallEnv(ipad6().id)));
    // Nothing came: that didn't work, and Enter tries again.
    let (failed, _) = step(app, flow.clone(), Event::Timeout);
    assert_eq!(failed.hand, Some(Hand { row: 0, again: true }));
    assert!(failed.hand_waits() && failed.timer().is_none());
    assert!(matches!(failed.state, State::DfuAgain { by_hand: true, .. }));
    let (again, _) = step(app, failed, Event::Continue);
    assert_eq!(again.hand, Some(Hand { row: 1, again: false }));
    assert_eq!(again.timer(), Some(("hand-1", GET_READY)));
    // Stop (Esc) while it counts: back at Start.
    let (stopped, _) = step(app, again, Event::Cancel);
    assert!(stopped.hand.is_none() && stopped.hand_waits());
    // DFU mode by hand without Start is taken as ever.
    let (flow, _) = by_hand(terminal());
    let (reached, _) = steps_in(app, flow, vec![Event::Detached { id: ipad.id.clone() }, dfu(ipad6())]);
    assert!(matches!(reached.state, State::CreateAccount { env: None, .. }), "{:?}", reached.state);
    // Recovery mode instead (Home held with the cable in): the guided
    // run's steps, and no countdown of the buttons' behind them.
    let (flow, _) = by_hand(terminal());
    let (flow, _) = steps_in(app, flow, vec![Event::Continue, Event::Detached { id: ipad.id.clone() }, seen(ipad6(), UsbMode::Recovery)]);
    assert!(flow.state.recovery().is_some() && flow.hand.is_none(), "{:?}", flow.state);
    // The window's list counts nothing: its Enter starts no run.
    let (window, _) = steps_in(app, Flow::new(), vec![seen(ipad.clone(), UsbMode::Normal), Event::SetOptions(Options { skip_recovery: true, ..Options::default() }), Event::Skip, Event::ConfirmSkip]);
    assert!(matches!(window.state, State::DfuAgain { by_hand: true, .. }) && !window.hand_waits());
    let (window, e) = step(app, window, Event::Continue);
    assert!(e.is_empty() && window.hand.is_none() && window.timer().is_none());
    // The power cord's steps wait; there is nothing to start.
    let tv = State::DfuAgain { device: apple_tv_4k(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: false, by_hand: true, started: false };
    let flow = Flow { state: tv, options: terminal(), ..Flow::new() };
    assert!(!flow.hand_waits());
    assert!(step(app, flow, Event::Continue).0.hand.is_none());
}

// ---- A running Linux that wants its password ----

/// `orchard dfu enter` (or a launch of another entry) on a running Debian,
/// by a program that asks: the round, its restart sent, the name known.
fn from_linux() -> Flow {
    let options = Options { stop_in_dfu: true, wait_for_start: true, asks_linux_password: true, ..Options::default() };
    let flow = Flow { options, ..Flow::new() };
    let (flow, e) = steps_in(App::Launcher, flow, vec![seen(ipad6(), UsbMode::Installed), Event::Runs(Some("Debian".into())), Event::Continue]);
    // The command line's Start (Enter) is the press for the restart.
    assert!(!e.iter().any(|e| matches!(e, Effect::RestartLinuxIntoRecovery(_))), "{e:?}");
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), awaits_start: true, .. }), "{:?}", flow.state);
    let (flow, e) = step(App::Launcher, flow, Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(ipad6().id)]);
    flow
}

#[test]
fn a_running_linux_is_asked_for_its_password_before_it_restarts_into_recovery_mode() {
    let app = App::Launcher;
    let flow = from_linux();
    assert_eq!(flow.runs.as_deref(), Some("Debian"));
    assert!(flow.linux_password.is_none());
    // It wants its user's password: asked over the round's screen.
    let (flow, e) = step(app, flow, Event::LinuxNeedsPassword { user: Some("tablet".into()) });
    assert!(e.is_empty());
    assert_eq!(flow.linux_password, Some(LinuxPassword { user: Some("tablet".into()), ..LinuxPassword::default() }));
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), .. }));
    // Enter on nothing sends nothing.
    let (flow, e) = step(app, flow, Event::Continue);
    assert!(e.is_empty() && !flow.linux_password.as_ref().unwrap().busy);
    // Typed and sent: tried on the device, once.
    let (flow, e) = steps_in(app, flow, vec![Event::EditLinuxPassword("wrong".into()), Event::Continue]);
    assert_eq!(e, vec![Effect::RestartLinuxWithPassword { id: ipad6().id, password: "wrong".into() }]);
    assert!(flow.linux_password.as_ref().unwrap().busy);
    let (flow, e) = steps_in(app, flow, vec![Event::EditLinuxPassword("other".into()), Event::Continue]);
    assert!(e.is_empty(), "one try at a time: {e:?}");
    // Not the one: asked again, emptied, with why.
    let (flow, _) = step(app, flow, Event::LinuxPasswordRefused);
    assert_eq!(flow.linux_password, Some(LinuxPassword { user: Some("tablet".into()), problem: Some(NOT_THE_PASSWORD.into()), ..LinuxPassword::default() }));
    let (flow, e) = steps_in(app, flow, vec![Event::EditLinuxPassword("secret".into()), Event::Continue]);
    assert_eq!(e, vec![Effect::RestartLinuxWithPassword { id: ipad6().id, password: "secret".into() }]);
    assert!(flow.linux_password.as_ref().unwrap().problem.is_none());
    // It restarts: off USB the question is gone, and in recovery mode the
    // guided run takes over as from iOS.
    let (flow, _) = step(app, flow, Event::Detached { id: ipad6().id });
    assert!(flow.linux_password.is_none());
    let (flow, e) = step(app, flow, recovery(ipad6()));
    assert!(e.contains(&Effect::PrepareRecovery(ipad6().id)) && flow.state.recovery().is_some(), "{e:?}");
    assert_eq!(flow.runs, None, "it no longer runs Debian");
    // The password never shows in what is logged.
    let said = format!("{:?} {:?}", Event::EditLinuxPassword("hunter2-pass".into()), Effect::RestartLinuxWithPassword { id: ipad6().id, password: "hunter2-pass".into() });
    assert!(!said.contains("hunter2"), "{said}");
}

#[test]
fn a_linux_that_refuses_or_is_not_asked_leaves_the_round_to_the_buttons() {
    let app = App::Launcher;
    // Esc at the question: the round's screen again; Start tries once more.
    let (flow, _) = steps_in(app, from_linux(), vec![Event::LinuxNeedsPassword { user: None }, Event::Cancel]);
    assert!(flow.linux_password.is_none());
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), awaits_start: true, by_hand: false, .. }), "{:?}", flow.state);
    let (_, e) = step(app, flow.clone(), Event::Continue);
    assert_eq!(e, vec![Effect::RestartLinuxIntoRecovery(ipad6().id)]);
    // "Buttons only" there: the by-hand steps, nothing sent to the device,
    // and their countdown on Start.
    let (hand, e) = steps_in(app, flow.clone(), vec![Event::SetOptions(Options { skip_recovery: true, ..flow.options.clone() }), Event::Continue]);
    assert!(e.is_empty(), "{e:?}");
    assert!(matches!(hand.state, State::DfuAgain { by_hand: true, awaits_start: false, .. }) && hand.hand_waits(), "{:?}", hand.state);
    assert!(hand.options.asks_linux_password, "the program's, whatever the Options say");
    // It doesn't answer: said, and Start tries again (as before).
    let (silent, _) = step(app, from_linux(), Event::RecoveryFailed("the device is on USB, but SSH to it did not get in".into()));
    assert!(silent.enter_problem.is_some() && silent.linux_refusal.is_none());
    assert!(matches!(silent.state, State::DfuAgain { awaits_start: true, by_hand: false, .. }), "{:?}", silent.state);
    // The reason stays while it still runs Linux, whatever else comes.
    let (silent, _) = step(app, silent, seen(ipad6(), UsbMode::Installed));
    assert!(silent.enter_problem.is_some());
    // It refuses this computer altogether (no key signs in, sudo says no
    // whatever the password, the restart doesn't go): the buttons do it.
    for (refusal, text) in [
        (LinuxRefusal::SignIn, "This computer can't sign in to Debian, so the buttons restart it."),
        (LinuxRefusal::NotAllowed, "Debian doesn't let this computer restart it, so the buttons do."),
        (LinuxRefusal::Restart, "Debian couldn't restart into recovery, so the buttons do it."),
    ] {
        let (flow, e) = steps_in(app, from_linux(), vec![Event::LinuxNeedsPassword { user: None }, Event::LinuxRefused(refusal, "tablet is not in the sudoers file".into())]);
        assert!(e.is_empty());
        assert!(matches!(flow.state, State::DfuAgain { by_hand: true, awaits_start: false, seen: Some(UsbMode::Installed), .. }), "{:?}", flow.state);
        assert_eq!((flow.linux_refusal, flow.enter_problem.as_deref()), (Some(refusal), Some("tablet is not in the sudoers file")));
        assert!(flow.linux_password.is_none() && flow.hand_waits());
        assert_eq!(linux_refusal_text(refusal, flow.runs.as_deref().unwrap()), text);
        // With the buttons: off USB, then DFU mode, where the round ends.
        let (flow, _) = steps_in(app, flow, vec![Event::Detached { id: ipad6().id }]);
        assert!(flow.linux_refusal.is_none() && flow.enter_problem.is_none());
        let (flow, _) = step(app, flow, dfu(ipad6()));
        assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", flow.state);
    }
    // Nothing of it without a round from a running Linux.
    let (flow, _) = steps(App::Installer, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::LinuxNeedsPassword { user: None }, Event::LinuxRefused(LinuxRefusal::SignIn, "no".into())]);
    assert!(flow.linux_password.is_none() && flow.linux_refusal.is_none() && matches!(flow.state, State::Found { .. }));
}

// ---- The split in bytes (the terminal's storage screen) ----

const GB: u64 = 1_000_000_000;

/// The split screen of a flow, with the companion there.
fn split_flow(layout: Layout) -> Flow {
    steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Continue, Event::IpadosReady { layout }]).0
}

#[test]
fn a_size_in_bytes_is_resized_to_exactly_that() {
    let bytes = 63_500_000_000;
    let (flow, e) = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(bytes), Event::Approve(true), Event::Continue]);
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: bytes }], "no StartSplit in whole GB");
    assert!(matches!(flow.state, State::Splitting { omarchy_gb: 64, .. }), "{:?}", flow.state);
    // The whole GB follow the mark, for every rule on them.
    let (flow, _) = step(App::Installer, split_flow(fresh()), Event::SetIpadosBytes(100 * GB));
    assert!(matches!(flow.state, State::ChooseSplit { omarchy_gb: 28, .. }));
    assert_eq!(flow.space_check().map(|c| c.chosen_gb), Some(28));
    // Below what iPadOS needs (41 GB used, and room to run in): nothing.
    let (flow, e) = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(41 * GB), Event::Approve(true), Event::Continue]);
    assert!(e.is_empty() && matches!(flow.state, State::ChooseSplit { .. }));
    // Less than the system needs (10 GB): nothing, unless the run only makes room.
    let events = vec![Event::SetIpadosBytes(125 * GB), Event::Approve(true), Event::Continue];
    let (flow, e) = steps_in(App::Installer, split_flow(fresh()), events.clone());
    assert!(e.is_empty() && matches!(flow.state, State::ChooseSplit { .. }));
    let mut room = split_flow(fresh());
    room.options.only_room = true;
    let (_, e) = steps_in(App::Installer, room.clone(), events);
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 125 * GB }]);
    // ... where the smallest iOS size is still checked.
    let (_, e) = steps_in(App::Installer, room, vec![Event::SetIpadosBytes(41 * GB), Event::Approve(true), Event::Continue]);
    assert!(e.is_empty());
    // The size it has always fits, however full it is.
    let full = Layout { ipados_gb: 64, ipados_used_gb: 64, ..split_before() };
    let (_, e) = steps_in(App::Installer, split_flow(full), vec![Event::SetIpadosBytes(64 * GB), Event::Approve(true), Event::Continue, Event::Continue]);
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 64 * GB }]);
    // Partitions that go are confirmed first, as in whole GB.
    let (flow, e) = steps_in(App::Installer, split_flow(split_before()), vec![Event::SetIpadosBytes(60 * GB), Event::Approve(true), Event::Continue]);
    assert!(flow.confirming_split && e.is_empty());
    let (_, e) = step(App::Installer, flow, Event::Continue);
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 60 * GB }]);
    // Not without the companion, nor unapproved.
    let (_, e) = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(bytes), Event::Continue]);
    assert!(e.is_empty());
    let (_, e) = steps_in(App::Installer, split_flow(fresh()), vec![Event::CompanionLost, Event::SetIpadosBytes(bytes), Event::Approve(true), Event::Continue]);
    assert!(e.is_empty());
}

#[test]
fn gb_frontends_split_as_before() {
    // The window's slider, never a size in bytes.
    let (flow, e) = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetOmarchySize(40), Event::Approve(true), Event::Continue]);
    assert_eq!(e, vec![Effect::StartSplit { omarchy_gb: 40 }]);
    assert_eq!(flow.split_bytes, None);
    // A slider moved after a mark in bytes takes over again.
    let (_, e) = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(63_500_000_000), Event::SetOmarchySize(40), Event::Approve(true), Event::Continue]);
    assert_eq!(e, vec![Effect::StartSplit { omarchy_gb: 40 }]);
    // A new layout starts at its own suggestion, in whole GB.
    let (flow, _) = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(63_500_000_000), Event::IpadosReady { layout: fresh() }]);
    assert_eq!(flow.split_bytes, None);
    assert!(matches!(flow.state, State::ChooseSplit { omarchy_gb: 64, approved: false, .. }));
    // The mark is the split screen's alone.
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::SetIpadosBytes(5), Event::MarkSnapshot(true)]);
    assert!(flow.split_bytes.is_none() && !flow.snapshot_marked);
}

/// 64 GB, 20 GB used, 19 GB of them held by a snapshot that can go.
fn held_layout() -> Layout {
    Layout {
        total_gb: 64,
        ipados_gb: 64,
        ipados_used_gb: 20,
        ipados_floor_gb: 45,
        exact: None,
        snapshot: Some(HeldSnapshot { name: "com.apple.os.update-AB".into(), frees_gb: Some(19), removable: true, runs_from: false, reason: None }),
        outside: vec![],
        goes: None,
        outside_bytes: 0,
        stays: vec![],
    }
}

#[test]
fn the_marked_snapshot_goes_first_and_the_size_holds() {
    let l = held_layout();
    assert_eq!((l.least_ipados(false), l.least_ipados(true)), (45 * GB + HEADROOM_BYTES, GB + HEADROOM_BYTES));
    // 30 GB for iOS: below what it keeps with the snapshot, fine without.
    let marked = vec![Event::MarkSnapshot(true), Event::SetIpadosBytes(30 * GB), Event::Approve(true), Event::Continue];
    let (flow, e) = steps_in(App::Installer, split_flow(l.clone()), marked.clone());
    assert_eq!(e, vec![Effect::RemoveSnapshot { name: "com.apple.os.update-AB".into() }]);
    assert!(flow.removing_snapshot && matches!(flow.state, State::ChooseSplit { .. }));
    assert_eq!(flow.split_after_snapshot, Some(30 * GB));
    // Once at a time.
    let (flow, e) = step(App::Installer, flow, Event::Continue);
    assert!(e.is_empty());
    // It is gone: the resize starts at the size approved, without asking.
    let freed = Layout { ipados_floor_gb: 0, ipados_used_gb: 1, snapshot: None, ..l.clone() };
    let (after, e) = step(App::Installer, flow.clone(), Event::IpadosReady { layout: freed.clone() });
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 30 * GB }]);
    assert!(matches!(after.state, State::Splitting { omarchy_gb: 34, .. }), "{:?}", after.state);
    assert!(after.split_after_snapshot.is_none() && !after.snapshot_marked);
    // Unmarked, the same size is below what it keeps: nothing.
    let (_, e) = steps_in(App::Installer, split_flow(l.clone()), vec![Event::SetIpadosBytes(30 * GB), Event::Approve(true), Event::Continue]);
    assert!(e.is_empty());
    // The smallest size marked is the device's own word once it is gone.
    let smallest = vec![Event::MarkSnapshot(true), Event::SetIpadosBytes(l.least_ipados(true)), Event::Approve(true), Event::Continue];
    let (flow, _) = steps_in(App::Installer, split_flow(l.clone()), smallest);
    let measured = Layout { exact: Some(Exact { total: 64 * GB, ipados: 64 * GB, used: GB, floor: GB + 300_000_000 }), ..freed.clone() };
    let (_, e) = step(App::Installer, flow, Event::IpadosReady { layout: measured });
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: GB + 300_000_000 + HEADROOM_BYTES }]);
    // A refusal: nothing is resized, the box says why, the size is asked again.
    let (flow, _) = steps_in(App::Installer, split_flow(l.clone()), marked.clone());
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::SnapshotRefused("it is in use".into()), Event::IpadosReady { layout: l.clone() }]);
    assert!(e.is_empty() && flow.split_after_snapshot.is_none());
    assert!(matches!(flow.state, State::ChooseSplit { approved: false, .. }));
    // Partitions approved with it go without a second question, if they
    // are the ones that were there.
    let with_parts = Layout { ipados_gb: 50, outside: vec![Partition { name: "Debian".into(), filesystem: "ext4".into(), gb: 14 }], ..l.clone() };
    let typed = vec![Event::MarkSnapshot(true), Event::SetIpadosBytes(30 * GB), Event::Approve(true), Event::Continue, Event::Continue];
    let (flow, e) = steps_in(App::Installer, split_flow(with_parts.clone()), typed.clone());
    assert_eq!(e, vec![Effect::RemoveSnapshot { name: "com.apple.os.update-AB".into() }]);
    let (_, e) = step(App::Installer, flow.clone(), Event::IpadosReady { layout: Layout { ipados_gb: 50, outside: with_parts.outside.clone(), ..freed.clone() } });
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 30 * GB }]);
    // Another partition than was named: asked again, nothing resized.
    let other = Layout { ipados_gb: 50, outside: vec![Partition { name: "Fedora".into(), filesystem: "ext4".into(), gb: 14 }], ..freed.clone() };
    let (flow, e) = step(App::Installer, flow, Event::IpadosReady { layout: other });
    assert!(e.is_empty() && matches!(flow.state, State::ChooseSplit { approved: false, .. }) && flow.split_after_snapshot.is_none());
    // One iOS runs from: renamed, restarted, removed, and then the size.
    let running = Layout { snapshot: Some(HeldSnapshot { removable: false, runs_from: true, ..l.snapshot.clone().unwrap() }), ..l.clone() };
    let (flow, e) = steps_in(App::Installer, split_flow(running), marked);
    assert_eq!(e, vec![Effect::RenameSnapshot { name: "com.apple.os.update-AB".into() }]);
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::SnapshotRenamed, dfu(ipad6())]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    assert_eq!(flow.split_after_snapshot, Some(30 * GB));
    let (flow, e) = step(App::Installer, flow, Event::IpadosReady { layout: l.clone() });
    assert_eq!(e, vec![Effect::RemoveSnapshot { name: "com.apple.os.update-AB".into() }]);
    let (_, e) = step(App::Installer, flow, Event::IpadosReady { layout: freed });
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 30 * GB }]);
}

#[test]
fn a_size_that_no_longer_fits_is_asked_again() {
    let marked = vec![Event::MarkSnapshot(true), Event::SetIpadosBytes(10 * GB), Event::Approve(true), Event::Continue];
    let (flow, _) = steps_in(App::Installer, split_flow(held_layout()), marked);
    // Without its snapshot iOS still keeps 24 GB.
    let still = Layout { ipados_floor_gb: 24, ipados_used_gb: 20, snapshot: None, ..held_layout() };
    let (flow, e) = step(App::Installer, flow, Event::IpadosReady { layout: still });
    assert!(e.is_empty(), "{e:?}");
    assert!(matches!(flow.state, State::ChooseSplit { approved: false, .. }));
    assert_eq!(flow.split_problem.as_deref(), Some("iPadOS needs 24.5 GB without its snapshot too: choose its size again."));
    assert!(flow.split_after_snapshot.is_none() && flow.split_bytes.is_none());
    // The next mark is a new try.
    let (flow, _) = step(App::Installer, flow, Event::SetIpadosBytes(30 * GB));
    assert!(flow.split_problem.is_none());
    // Left behind with the split's way.
    let (flow, _) = steps_in(App::Installer, split_flow(held_layout()), vec![Event::MarkSnapshot(true), Event::SetIpadosBytes(30 * GB), Event::Approve(true), Event::Continue, dfu(ipad6())]);
    assert!(matches!(flow.state, State::Found { .. }) && flow.split_after_snapshot.is_none() && !flow.snapshot_marked);
}

#[test]
fn cancel_goes_out_only_while_it_splits() {
    let splitting = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(60 * GB), Event::Approve(true), Event::Continue]).0;
    let (flow, e) = step(App::Installer, splitting.clone(), Event::CancelSplit);
    assert_eq!(e, vec![Effect::CancelSplit]);
    assert!(flow.split_cancelling && matches!(flow.state, State::Splitting { .. }));
    // Once.
    let (flow, e) = step(App::Installer, flow, Event::CancelSplit);
    assert!(e.is_empty());
    // It couldn't be: the resize goes on, and the screen says so.
    let (went_on, _) = step(App::Installer, flow.clone(), Event::SplitCancelFailed("your iPad wasn't found".into()));
    assert!(!went_on.split_cancelling && matches!(went_on.state, State::Splitting { .. }));
    assert_eq!(went_on.split_problem.as_deref(), Some("your iPad wasn't found"));
    // It was: as a split that stopped, with why.
    let (stopped, _) = step(App::Installer, flow, Event::SplitRefused("the resize was cancelled".into()));
    assert!(matches!(stopped.state, State::WaitingForIpados { .. }) && !stopped.split_cancelling);
    assert_eq!(stopped.split_problem.as_deref(), Some("the resize was cancelled"));
    // Anywhere else nothing goes out.
    for flow in [split_flow(fresh()), steps_in(App::Installer, splitting, vec![Event::SplitFinished { ok: true }]).0, Flow::new()] {
        let (flow, e) = step(App::Installer, flow, Event::CancelSplit);
        assert!(e.is_empty() && !flow.split_cancelling, "{:?}", flow.state);
    }
}

#[test]
fn a_storage_that_was_so_already_says_so() {
    let splitting = steps_in(App::Installer, split_flow(split_before()), vec![Event::SetIpadosBytes(64 * GB), Event::Approve(true), Event::Continue, Event::Continue]).0;
    assert!(!splitting.split_unchanged);
    let (flow, _) = steps_in(App::Installer, splitting.clone(), vec![Event::SplitUnchanged, Event::SplitFinished { ok: true }]);
    assert!(matches!(flow.state, State::SplitDone { .. }) && flow.split_unchanged);
    // One that was resized doesn't.
    let (flow, _) = step(App::Installer, splitting, Event::SplitFinished { ok: true });
    assert!(!flow.split_unchanged);
    // It belongs to that split: the next one starts without it.
    let again = steps_in(App::Installer, split_flow(split_before()), vec![Event::SetIpadosBytes(64 * GB), Event::Approve(true), Event::Continue, Event::Continue, Event::SplitUnchanged, Event::SplitFinished { ok: true }, Event::Continue]).0;
    assert!(!again.split_unchanged, "{:?}", again.state);
    let (flow, _) = step(App::Installer, Flow::new(), Event::SplitUnchanged);
    assert!(!flow.split_unchanged);
}

// ---- The route question (the terminal's "Access method") ----

/// The access routes as routes.toml gives them to a chip that has them
/// all but the ramdisk, which `ramdisk` adds first.
fn routed(os: &str, a11: bool, ramdisk: bool) -> Device {
    let mut access = vec![
        Access { named: false, helper: Helper::Palera1n, versions: vec![(v("15.0"), None)] },
        Access { named: false, helper: Helper::Amethyst, versions: vec![(v("12.0"), Some(v("13.7")))] },
        Access { named: false, helper: Helper::Checkra1n, versions: vec![(v("12.0"), Some(v("14.8.1")))] },
        Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1")))] },
    ];
    if ramdisk {
        access.insert(0, Access { named: true, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] });
    }
    Device { os: OsVersion::Exact(v(os)), a11, routes: Routes { access, boot: a10().boot, kdfu: false, from_dfu: false }, ..ipad6() }
}

#[test]
fn the_ramdisk_route_is_recommended_before_the_a11() {
    use Helper::*;
    assert_eq!(rules::helper_choices(&routed("17.7.11", false, true), true), [Ramdisk, Palera1n, Dopamine]);
    assert_eq!(rules::helper_choices(&routed("12.5.8", false, true), true), [Ramdisk, Amethyst, Checkra1n]);
    // Wherever the data puts it.
    let mut last = routed("15.3.1", false, true);
    last.routes.access.rotate_left(1);
    assert_eq!(rules::helper_choices(&last, true), [Ramdisk, Palera1n, Dopamine]);
    // Board data from before: the routes it has, its default first.
    assert_eq!(rules::helper_choices(&routed("17.7.11", false, false), true), [Palera1n, Dopamine]);
    // One that doesn't run its own system: an app can't be put on it.
    assert_eq!(rules::helper_choices(&routed("17.7.11", false, true), false), [Ramdisk, Palera1n]);
    assert_eq!(rules::helper_choices(&Device { os: OsVersion::Unknown, ..routed("17.7.11", false, true) }, false), [Ramdisk, Palera1n, Checkra1n]);
}

#[test]
fn on_the_a11_dopamine_goes_first_and_the_ramdisk_route_is_offered_last() {
    use Helper::*;
    assert_eq!(rules::helper_choices(&routed("16.7.16", true, false), true), [Dopamine, Palera1n, Ramdisk]);
    // Where Dopamine doesn't take the version.
    assert_eq!(rules::helper_choices(&routed("26.2", true, false), true), [Palera1n, Ramdisk]);
    assert_eq!(rules::helper_choices(&routed("16.7.16", true, false), false), [Palera1n, Ramdisk]);
}

#[test]
fn a_program_that_recommends_takes_the_first_choice_and_the_window_the_datas_default() {
    let terminal = Options { recommend_named: true, ..Options::default() };
    let ipad = routed("17.7.11", false, true);
    // The data marks the ramdisk route as taken only by name.
    assert_eq!(rules::helper(&Options::default(), &ipad), Some(Helper::Palera1n));
    assert_eq!(rules::helper(&terminal, &ipad), Some(Helper::Ramdisk));
    // A choice stays a choice.
    let chosen = |helper| Options { helper: Some(helper), ..terminal.clone() };
    assert_eq!(rules::helper(&chosen(Helper::Dopamine), &ipad), Some(Helper::Dopamine));
    // One that doesn't fit the version gives way to the recommended one.
    assert_eq!(rules::helper(&chosen(Helper::Checkra1n), &ipad), Some(Helper::Ramdisk));
    // The A11: Dopamine first; the ramdisk route only where it is chosen,
    // and only for the program that offers it there.
    let a11 = routed("16.7.16", true, false);
    assert_eq!(rules::helper(&terminal, &a11), Some(Helper::Dopamine));
    assert_eq!(rules::helper(&chosen(Helper::Ramdisk), &a11), Some(Helper::Ramdisk));
    assert_eq!(rules::helper(&Options { helper: Some(Helper::Ramdisk), ..Options::default() }, &a11), Some(Helper::Dopamine));
    // The flow's tools and its helper follow the same rule.
    let flow = Flow { state: State::Found { device: ipad.clone(), mode: UsbMode::Normal, confirm_skip: false, restart: false }, options: terminal.clone(), ..Flow::new() };
    assert_eq!(flow.helper(), Some(Helper::Ramdisk));
    // SetOptions keeps what is the program's.
    let (flow, _) = step(App::Installer, flow, Event::SetOptions(Options { helper: Some(Helper::Palera1n), ..Options::default() }));
    assert!(flow.options.recommend_named && flow.helper() == Some(Helper::Palera1n));
}

// ---- The A11's question ----

fn a11_flow(helper: Helper, asks: bool, mode: UsbMode) -> Flow {
    let options = Options { helper: Some(helper), recommend_named: true, asks_passcode_history: asks, ..Options::default() };
    let flow = Flow { options, ..Flow::new() };
    steps_in(App::Installer, flow, vec![Event::Started, seen(routed("16.7.16", true, false), mode)]).0
}

#[test]
fn the_a11_is_asked_about_its_passcode_history_before_palera1n_or_the_ramdisk() {
    let phone = routed("16.7.16", true, false);
    for helper in [Helper::Palera1n, Helper::Ramdisk] {
        let (flow, e) = step(App::Installer, a11_flow(helper, true, UsbMode::Normal), Event::Continue);
        assert!(flow.confirming_a11 && matches!(flow.state, State::Found { .. }), "{helper:?}");
        assert!(!e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::BootIpadosWithOverlay(_) | Effect::ConfirmA11)), "{e:?}");
        // Nothing goes on while it is open.
        let (flow, e) = step(App::Installer, flow, Event::Continue);
        assert!(e.is_empty() && flow.confirming_a11);
        // Yes, or not sure: nothing is started, and Continue asks again.
        for leave in [Event::ConfirmA11(true), Event::Cancel] {
            let (left, e) = step(App::Installer, flow.clone(), leave);
            assert!(e.is_empty() && !left.confirming_a11 && left.a11_confirmed.is_none() && matches!(left.state, State::Found { .. }));
            let (left, _) = step(App::Installer, left, Event::Continue);
            assert!(left.confirming_a11);
        }
        // Never: the runtime is told, and the round begins.
        let (flow, e) = step(App::Installer, flow, Event::ConfirmA11(false));
        assert_eq!(e[..2], [Effect::ConfirmA11, Effect::EnterRecovery(phone.id.clone())], "{helper:?}");
        // (palera1n's overlay is built from here on, for the start to come.)
        assert_eq!(fetches(&e), if helper == Helper::Palera1n { vec![Asset::Overlay] } else { vec![] });
        assert!(matches!(flow.state, State::DfuAgain { why: Again::Prepare, .. }) && !flow.confirming_a11);
        assert_eq!(flow.a11_confirmed, Some(phone.id.clone()));
        // Not asked again for this phone.
        let (flow, e) = steps_in(App::Installer, flow, vec![dfu(phone.clone())]);
        assert!(e.contains(&Effect::BootIpadosWithOverlay(phone.id.clone())) || flow.boot_waiting.is_some(), "{e:?}");
        assert!(!flow.confirming_a11);
    }
    // A program that doesn't ask (the window), another helper, another chip: straight on.
    let straight = [a11_flow(Helper::Palera1n, false, UsbMode::Normal), a11_flow(Helper::Dopamine, true, UsbMode::Normal)];
    for flow in straight {
        let (flow, e) = step(App::Installer, flow, Event::Continue);
        assert!(!flow.confirming_a11 && !e.is_empty(), "{:?}", flow.state);
    }
    let other = Flow { options: Options { asks_passcode_history: true, ..Options::default() }, ..Flow::new() };
    let (flow, _) = steps_in(App::Installer, other, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal), Event::Continue]);
    assert!(!flow.confirming_a11 && matches!(flow.state, State::DfuAgain { .. }));
    // An answer nobody asked for does nothing.
    let (flow, e) = step(App::Installer, a11_flow(Helper::Ramdisk, true, UsbMode::Normal), Event::ConfirmA11(false));
    assert!(e.is_empty() && flow.a11_confirmed.is_none());
}

#[test]
fn an_a11_that_reaches_dfu_mode_unasked_waits_there_for_the_answer() {
    let phone = routed("16.7.16", true, false);
    // Found in DFU mode: Continue would start the helper at once.
    for helper in [Helper::Palera1n, Helper::Ramdisk] {
        let found = a11_flow(helper, true, UsbMode::Dfu);
        let (flow, e) = step(App::Installer, found, Event::Continue);
        assert!(flow.confirming_a11 && !e.contains(&Effect::BootIpadosWithOverlay(phone.id.clone())));
    }
    // A round nothing asked before (the storage wasn't split: back for it),
    // DFU mode by hand: the start is held, not sent.
    let flow = Flow { state: State::NotPrepared { device: phone.clone(), env: None }, at: Some((phone.id.clone(), UsbMode::Install)), ..a11_flow(Helper::Ramdisk, true, UsbMode::Normal) };
    let (flow, e) = steps_in(App::Installer, flow, vec![dfu(phone.clone())]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    assert!(flow.confirming_a11 && flow.a11_waiting);
    assert!(!e.contains(&Effect::BootIpadosWithOverlay(phone.id.clone())), "{e:?}");
    // Never: it starts.
    let (went, e) = step(App::Installer, flow.clone(), Event::ConfirmA11(false));
    assert_eq!(e, vec![Effect::ConfirmA11, Effect::BootIpadosWithOverlay(phone.id.clone())]);
    assert!(!went.confirming_a11 && !went.a11_waiting);
    // Yes, or not sure: nothing starts; the phone is found in DFU mode again.
    let (stayed, e) = step(App::Installer, flow.clone(), Event::ConfirmA11(true));
    assert!(e.is_empty() && matches!(stayed.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", stayed.state);
    assert!(!stayed.confirming_a11 && !stayed.a11_waiting);
    // The phone left meanwhile: the question goes with the start it held.
    let (gone, _) = steps_in(App::Installer, flow, vec![Event::ChainFailed("gone".into())]);
    assert!(!gone.a11_waiting && !gone.confirming_a11);
}

#[test]
fn a_passcode_set_now_blocks_the_ramdisk_route_too_where_the_history_is_asked() {
    let locked = Device { passcode: Some(true), ..routed("16.7.16", true, false) };
    let asks = Options { helper: Some(Helper::Ramdisk), recommend_named: true, asks_passcode_history: true, ..Options::default() };
    let view = rules::found(App::Installer, &asks, &locked, UsbMode::Normal, false);
    assert_eq!((view.next, view.can_continue), (rules::Next::PasscodeBlocksPalera1n, false));
    // palera1n as ever, whoever asks.
    let palera1n = Options { helper: Some(Helper::Palera1n), ..Options::default() };
    assert_eq!(rules::found(App::Installer, &palera1n, &locked, UsbMode::Normal, false).next, rules::Next::PasscodeBlocksPalera1n);
    // Dopamine works whatever the passcode.
    let dopamine = Options { helper: Some(Helper::Dopamine), ..asks };
    assert!(rules::found(App::Installer, &dopamine, &locked, UsbMode::Normal, false).can_continue);
}

// ---- The storage settled before DFU mode (the terminal) ----
//
// `whole_ipad` is what lets the install take the whole disk. It may be set
// only by an approval on a layout the person saw, or by an agreement that
// holds the layout the install system read. Everything else asks again and
// erases nothing.

/// A flow of a program that settles the storage before DFU mode, with its
/// files here: the device found in `mode`.
fn settling(device: Device, mode: UsbMode) -> Flow {
    let options = Options { settles_storage: true, wait_for_start: true, restart_linux: true, ..Options::default() };
    let (mut flow, _) = steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started, seen(device, mode)]);
    for asset in assets::ALL {
        flow.assets.set(asset, AssetState::Ready);
    }
    flow
}

fn part(name: &str, gb: u32) -> Partition {
    Partition { name: name.into(), filesystem: "ext4".into(), gb }
}

/// The disk as an install system (or a running Linux) reads it: iOS, then
/// `outside`, the system going where `replaces` is (None: into free space).
fn disk(ipados_gb: u32, outside: Vec<Partition>, replaces: Option<usize>) -> Layout {
    let room = u64::from(128 - ipados_gb) * GB;
    let bytes = replaces.map_or(room.saturating_sub(BOOT_BYTES), |i| u64::from(outside[i].gb) * GB);
    let boot = outside.iter().position(|p| p.name == "BOOT");
    Layout { total_gb: 128, ipados_gb, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, goes: (ipados_gb < 128).then_some(Goes { bytes, replaces, boot }), outside, outside_bytes: room, stays: vec![] }
}

/// "Erase iPadOS" approved on Found, as the terminal's typed word sends it.
fn erase_from_found() -> Vec<Event> {
    vec![Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]
}

/// From the round's screen into DFU mode, where the install system starts.
fn into_dfu(flow: Flow) -> (Flow, Vec<Effect>) {
    let id = flow.state.device().expect("a device").clone();
    steps_in(App::Installer, flow, vec![Event::Continue, Event::Detached { id: id.id.clone() }, dfu(id)])
}

/// Whether anything in `effects` writes to the device's storage.
fn writes(effects: &[Effect]) -> bool {
    effects.iter().any(|e| matches!(e, Effect::PrepareInstall | Effect::StartInstall(_)))
}

#[test]
fn erase_chosen_before_dfu_mode_erases_only_the_storage_as_it_was_named() {
    let found = settling(on(ipad6(), "16.5"), UsbMode::Normal);
    assert!(found.erase_offered(App::Installer));
    // Asked and approved over Found: nothing is erased, nothing is "whole"
    // yet; the round into DFU mode begins as after Skip.
    let (flow, e) = steps_in(App::Installer, found.clone(), erase_from_found());
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, awaits_start: true, .. }), "{:?}", flow.state);
    assert!(!flow.whole_ipad && !writes(&e) && !flow.confirming_whole);
    assert_eq!(flow.agreed.as_ref().map(|a| (&a.device, &a.agreed)), Some((&ipad6().id, &agreed::Agreed::Whole(agreed::Whole { ipados_gb: None, outside: vec![] }))));
    let (flow, e) = into_dfu(flow);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && !flow.whole_ipad && !writes(&e));
    assert!(flow.agreed.is_some(), "kept through the round");
    // The install system reads iOS alone, as named: now the whole disk is
    // the install's, and the worker reads it again as all room.
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk(128, vec![], None) });
    assert!(flow.whole_ipad && flow.agreed.is_none() && flow.agreed_holds && !flow.storage_changed);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && !writes(&e), "{:?}", flow.state);
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk(0, vec![], None) });
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }) && flow.whole_ipad && flow.agreed_holds);
    assert_eq!(e, vec![Effect::PrepareInstall]);
    // Not approved: nothing is agreed, and Found stays.
    for events in [vec![Event::AskWholeIpad(true), Event::UseWholeIpad], vec![Event::UseWholeIpad], vec![Event::ApproveWholeIpad(true), Event::UseWholeIpad], vec![Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::Cancel, Event::UseWholeIpad]] {
        let (flow, e) = steps_in(App::Installer, found.clone(), events);
        assert!(flow.agreed.is_none() && !flow.whole_ipad && e.is_empty() && matches!(flow.state, State::Found { .. }));
    }
    // Nor on a board that can't start without its own system, nor into a disk file.
    let phone = settling(on(Device { arm: true, ..ipad6() }, "9.3.5"), UsbMode::Normal);
    assert!(!phone.erase_offered(App::Installer));
    let (flow, _) = steps_in(App::Installer, phone, erase_from_found());
    assert!(flow.agreed.is_none() && !flow.confirming_whole && matches!(flow.state, State::Found { .. }));
    let file = Flow { disk_install: true, ..found.clone() };
    assert!(!file.erase_offered(App::Installer));
    let (flow, _) = steps_in(App::Installer, file, erase_from_found());
    assert!(flow.agreed.is_none() && matches!(flow.state, State::Found { .. }));
}

#[test]
fn a_partition_nobody_named_asks_again_and_erases_nothing() {
    // "Erase iPadOS" named iOS alone; the install system finds a Debian after it.
    let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found());
    let (flow, _) = into_dfu(flow);
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1)) });
    assert!(!flow.whole_ipad && !writes(&e), "{e:?}");
    assert!(flow.storage_changed && !flow.agreed_holds && flow.agreed.is_none());
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }), "asked on the storage as it is");
    // The person can still erase it from here, on the layout now seen.
    assert!(flow.whole_ipad_from_here());
    // iOS gone already (a run before this one): nothing changed, nothing to say.
    let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Dfu), erase_from_found());
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk(0, vec![], None) });
    assert!(!flow.whole_ipad && !flow.storage_changed && !flow.agreed_holds);
    assert_eq!(e, vec![Effect::PrepareInstall], "nothing of anyone's is erased by it");
}

#[test]
fn skipping_on_a_running_linux_agrees_on_its_storage() {
    use agreed::{Agreed, Place};
    let linux = settling(ipad6(), UsbMode::Installed);
    // Its storage is read once, as soon as it is found running.
    let (again, e) = steps(App::Installer, vec![Event::Started]);
    let options = Options { settles_storage: true, wait_for_start: true, restart_linux: true, ..Options::default() };
    let (found, e2) = step(App::Installer, Flow { options, ..again }, seen(ipad6(), UsbMode::Installed));
    assert!(!e.contains(&Effect::ReadStorage(ipad6().id)) && e2.contains(&Effect::ReadStorage(ipad6().id)));
    assert!(found.reading_storage && found.storage.is_none());
    let (_, e) = step(App::Installer, found, seen(ipad6(), UsbMode::Installed));
    assert!(!e.contains(&Effect::ReadStorage(ipad6().id)), "once");
    let there = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let (flow, _) = step(App::Installer, linux.clone(), Event::StorageRead(Some(there.clone())));
    assert!(!flow.reading_storage && flow.storage.as_ref() == Some(&there));
    // Found there offers all three: resize (Continue), install as it is (Skip), erase.
    let State::Found { device, mode, .. } = &flow.state else { panic!("{:?}", flow.state) };
    let view = rules::found(App::Installer, &flow.options, device, *mode, false);
    assert!(view.can_continue && view.can_skip && view.can_erase);
    assert_eq!(flow.unasked(App::Installer), None);
    // Install on it as it is: the place it showed is what was agreed.
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::Skip, Event::ConfirmSkip]);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, seen: Some(UsbMode::Installed), awaits_start: true, .. }), "{:?}", flow.state);
    assert!(e.is_empty());
    let place = Place { erased: vec![("Debian".into(), 31)], ipados_gb: 96, bytes: 31 * GB };
    assert_eq!(flow.agreed.as_ref().map(|a| &a.agreed), Some(&Agreed::As(place)));
    assert!(flow.storage.is_some(), "while it still runs Linux");
    // Off Linux, the reading goes: the agreement is what stays of it.
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Continue, Event::Detached { id: ipad6().id }, seen(ipad6(), UsbMode::Recovery)]);
    assert!(flow.storage.is_none() && flow.agreed.is_some());
    // It couldn't be read: nothing is known, and skipping agrees on "beside" alone.
    let (flow, _) = steps_in(App::Installer, linux.clone(), vec![Event::StorageRead(None), Event::Skip, Event::ConfirmSkip]);
    assert_eq!(flow.agreed.as_ref().map(|a| &a.agreed), Some(&Agreed::Beside));
    // Erase there names everything the reading showed.
    let (flow, _) = steps_in(App::Installer, linux.clone(), vec![Event::StorageRead(Some(there.clone()))]);
    let (flow, _) = steps_in(App::Installer, flow, erase_from_found());
    let named = agreed::Whole { ipados_gb: Some(96), outside: vec![("BOOT".into(), 1), ("Debian".into(), 31)] };
    assert_eq!(flow.agreed.as_ref().map(|a| &a.agreed), Some(&Agreed::Whole(named)));
    assert!(!flow.whole_ipad);
    // A reading that comes for a device no longer running Linux is dropped.
    let (flow, _) = steps_in(App::Installer, linux, vec![seen(ipad6(), UsbMode::Dfu), Event::StorageRead(Some(there))]);
    assert!(flow.storage.is_none());
}

#[test]
fn an_agreed_place_prepares_as_the_install_system_comes_up() {
    let there = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let agreed_on = |layout: Layout| {
        let (flow, _) = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::StorageRead(Some(layout)), Event::Skip, Event::ConfirmSkip]);
        let (flow, _) = steps_in(App::Installer, flow, vec![Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6())]);
        assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && flow.agreed.is_some(), "{:?}", flow.state);
        flow
    };
    // The same storage: prepared at once, the erase approved as it was named.
    let (flow, e) = step(App::Installer, agreed_on(there.clone()), Event::EnvReady { layout: there.clone() });
    assert_eq!(e, vec![Effect::PrepareInstall]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: true, .. }), "{:?}", flow.state);
    assert!(flow.agreed_holds && !flow.storage_changed && flow.agreed.is_none() && !flow.whole_ipad);
    // The account, and it installs with no second question.
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::EditAccount(account()), Event::Continue]);
    assert!(matches!(flow.state, State::Installing { .. }), "{:?}", flow.state);
    assert_eq!(e, vec![Effect::StartInstall(account())]);
    // Within a GB it is the same storage.
    let near = Layout { ipados_gb: 97, outside: vec![part("BOOT", 1), part("Debian", 30)], goes: Some(Goes { bytes: 30_400_000_000, replaces: Some(1), boot: Some(0) }), ..there.clone() };
    let (flow, e) = step(App::Installer, agreed_on(there.clone()), Event::EnvReady { layout: near });
    assert!(flow.agreed_holds && e == vec![Effect::PrepareInstall]);
    // Another partition, another size, another place, one more partition,
    // iOS another size: asked again, nothing written.
    let others = [
        ("another partition", Layout { outside: vec![part("BOOT", 1), part("Fedora", 31)], ..there.clone() }),
        ("another size", Layout { ipados_gb: 64, outside: vec![part("BOOT", 1), part("Debian", 63)], goes: Some(Goes { bytes: 63 * GB, replaces: Some(1), boot: Some(0) }), outside_bytes: 64 * GB, ..there.clone() }),
        ("another place", Layout { outside: vec![part("BOOT", 1), part("Debian", 20), part("Debian", 11)], goes: Some(Goes { bytes: 11 * GB, replaces: Some(2), boot: Some(0) }), ..there.clone() }),
        ("one more erased", Layout { goes: None, ..there.clone() }),
        ("iOS another size", Layout { ipados_gb: 90, ..there.clone() }),
        ("free space instead", disk(96, vec![], None)),
    ];
    for (what, layout) in others {
        let (flow, e) = step(App::Installer, agreed_on(there.clone()), Event::EnvReady { layout });
        // (Into free space nothing of anyone's goes: prepared as ever.)
        assert!(!writes(&e) || what == "free space instead", "{what}: {e:?}");
        assert!(flow.storage_changed && !flow.agreed_holds && flow.agreed.is_none() && !flow.whole_ipad, "{what}");
        assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. } | State::NotPrepared { .. }), "{what}: {:?}", flow.state);
        // Install then asks for the erase, as it always did.
        if matches!(flow.state, State::CreateAccount { .. }) && what != "free space instead" {
            let (flow, e) = steps_in(App::Installer, flow, vec![Event::EditAccount(account()), Event::Continue]);
            assert!(matches!(flow.state, State::ConfirmErase { approved: false, .. }) && !writes(&e), "{what}: {:?}", flow.state);
        }
    }
    // Agreed "beside" (skipped where nothing was read): holds where nothing
    // goes, and never approves an erase.
    let beside = || {
        let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), vec![Event::Skip, Event::ConfirmSkip]);
        into_dfu(flow).0
    };
    let (flow, e) = step(App::Installer, beside(), Event::EnvReady { layout: disk(96, vec![], None) });
    assert!(flow.agreed_holds && !flow.storage_changed && e == vec![Effect::PrepareInstall]);
    assert!(matches!(flow.state, State::CreateAccount { erase_approved: false, .. }));
    let (flow, e) = step(App::Installer, beside(), Event::EnvReady { layout: there.clone() });
    assert!(!flow.agreed_holds && !flow.storage_changed && !writes(&e), "asked, with nothing to warn of");
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }));
}

#[test]
fn an_agreement_goes_with_the_device() {
    let whole = || steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found()).0;
    let ios_only = disk(128, vec![], None);
    // The start is given up (Start over) and another iPad is found: what
    // was agreed for the first one is gone, and skipping on the second
    // agrees on nothing but "beside".
    let (flow, _) = into_dfu(whole());
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Detached { id: ipad6().id }, Event::Timeout, Event::Retry]);
    assert!(matches!(flow.state, State::Connect) && flow.agreed.is_none(), "{:?}", flow.state);
    let other = on(ipad7(), "16.5");
    let (flow, _) = steps_in(App::Installer, flow, vec![seen(other.clone(), UsbMode::Normal), Event::Skip, Event::ConfirmSkip]);
    assert_eq!(flow.agreed.as_ref().map(|a| (&a.device, &a.agreed)), Some((&other.id, &agreed::Agreed::Beside)));
    let (flow, _) = into_dfu(flow);
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: ios_only.clone() });
    assert!(!flow.whole_ipad && matches!(flow.state, State::NotPrepared { .. }) && !writes(&e), "{:?}", flow.state);
    // An agreement for another device than the one the install system is
    // on never holds, however it got there.
    let (flow, _) = into_dfu(whole());
    let mut flow = flow;
    flow.agreed.as_mut().unwrap().device = ipad7().id;
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: ios_only.clone() });
    assert!(!flow.whole_ipad && flow.agreed.is_none() && !flow.agreed_holds && !writes(&e));
    // The device that left for good: back on Connect, then found again.
    let (flow, _) = steps_in(App::Installer, whole(), vec![Event::Detached { id: ipad6().id }]);
    assert!(flow.agreed.is_some(), "off USB on its way into DFU mode is no leaving");
    // Going back: the round left for Found (the device found again as it is).
    let (back, _) = steps_in(App::Installer, into_dfu(whole()).0, vec![Event::Timeout, Event::Retry]);
    assert!(matches!(back.state, State::Found { .. }) && back.agreed.is_none(), "{:?}", back.state);
    let (back, _) = steps_in(App::Installer, back, vec![Event::Skip, Event::ConfirmSkip]);
    let (back, e) = step(App::Installer, back, Event::EnvReady { layout: ios_only.clone() });
    assert!(!back.whole_ipad && !writes(&e), "what was agreed before going back is not what holds now");
}

#[test]
fn an_agreement_is_used_once() {
    let ios_only = disk(128, vec![], None);
    let there = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    // A start that didn't work has read nothing: the same run tries again
    // with what was agreed, and it is still held against the layout then.
    let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found());
    let (flow, _) = into_dfu(flow);
    let (flow, _) = step(App::Installer, flow, Event::ChainFailed("no".into()));
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }) && flow.agreed.is_some() && !flow.whole_ipad);
    let (flow, _) = step(App::Installer, flow, Event::Continue);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
    let (changed, e) = step(App::Installer, flow.clone(), Event::EnvReady { layout: there.clone() });
    assert!(!changed.whole_ipad && changed.storage_changed && !writes(&e));
    let (flow, _) = step(App::Installer, flow, Event::EnvReady { layout: ios_only.clone() });
    assert!(flow.whole_ipad);
    // The install system that read it went away and came back: the place
    // agreed on before is not agreed again.
    let (flow, _) = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::StorageRead(Some(there.clone())), Event::Skip, Event::ConfirmSkip]);
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6()), Event::EnvReady { layout: there.clone() }]);
    assert!(flow.agreed_holds && matches!(flow.state, State::CreateAccount { erase_approved: true, .. }));
    let (flow, e) = steps_in(App::Installer, flow, vec![dfu(ipad6()), Event::EnvReady { layout: there.clone() }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }), "{:?}", flow.state);
    assert!(!flow.agreed_holds && flow.agreed.is_none() && !e.contains(&Effect::PrepareInstall));
    // An install that failed and is tried again asks again too.
    let (flow, _) = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::StorageRead(Some(there.clone())), Event::Skip, Event::ConfirmSkip]);
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6()), Event::EnvReady { layout: there.clone() }, Event::EditAccount(account()), Event::Continue, Event::InstallFinished { ok: false }]);
    assert!(matches!(flow.state, State::InstallFailed { .. }) && flow.agreed.is_none() && !flow.agreed_holds);
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::Retry, dfu(ipad6()), Event::EnvReady { layout: there }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }) && !e.contains(&Effect::PrepareInstall), "{:?}", flow.state);
}

#[test]
fn the_window_is_never_agreed() {
    // A program that doesn't settle the storage before (the window): Found
    // offers no erase, its skip agrees on nothing, nothing is read from a
    // running Linux, and the install system's storage is asked as ever.
    let (found, _) = steps(App::Installer, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(!found.erase_offered(App::Installer));
    let State::Found { device, mode, .. } = &found.state else { panic!() };
    assert!(!rules::found(App::Installer, &found.options, device, *mode, false).can_erase);
    let (flow, e) = steps_in(App::Installer, found.clone(), erase_from_found());
    assert!(e.is_empty() && flow.agreed.is_none() && !flow.confirming_whole && matches!(flow.state, State::Found { .. }));
    let (flow, _) = steps_in(App::Installer, found, vec![Event::Skip, Event::ConfirmSkip]);
    assert!(flow.agreed.is_none() && matches!(flow.state, State::DfuAgain { why: Again::Install, .. }));
    let (flow, e) = steps_in(App::Installer, flow, vec![dfu(ipad6()), Event::EnvReady { layout: installed_layout() }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }) && !flow.agreed_holds && !flow.storage_changed);
    assert!(!e.contains(&Effect::PrepareInstall));
    let (flow, e) = steps(App::Installer, vec![Event::Started, seen(ipad6(), UsbMode::Installed), Event::StorageRead(Some(installed_layout()))]);
    assert!(!e.iter().any(|e| matches!(e, Effect::ReadStorage(_))) && flow.storage.is_none() && !flow.reading_storage);
    let State::Found { device, mode, .. } = &flow.state else { panic!() };
    assert_eq!(rules::found(App::Installer, &flow.options, device, *mode, false).next, rules::Next::LinuxRunning);
    // MakeRoom from the account's storage is the terminal's too.
    let (flow, _) = step(App::Installer, with_install_system(), Event::EnvReady { layout: installed_layout() });
    let (flow, e) = step(App::Installer, flow, Event::MakeRoom);
    assert!(e.is_empty() && matches!(flow.state, State::CreateAccount { .. }));
}

/// Nothing but the two ways sets `whole_ipad`: every event a frontend can
/// send without an approval, on every screen of an install up to the
/// install system and with an agreement pending, leaves it unset.
#[test]
fn nothing_else_takes_the_whole_disk() {
    let ios_only = disk(128, vec![], None);
    let there = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let found = settling(on(ipad6(), "16.5"), UsbMode::Normal);
    let linux = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::StorageRead(Some(there.clone()))]).0;
    let skipped = steps_in(App::Installer, found.clone(), vec![Event::Skip, Event::ConfirmSkip]).0;
    let placed = steps_in(App::Installer, linux.clone(), vec![Event::Skip, Event::ConfirmSkip]).0;
    let screens = vec![
        found.clone(),
        linux,
        skipped.clone(),
        into_dfu(skipped).0,
        placed.clone(),
        steps_in(App::Installer, placed, vec![Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6())]).0,
    ];
    let unapproved = [
        Event::Continue,
        Event::Skip,
        Event::ConfirmSkip,
        Event::MakeRoom,
        Event::Approve(true),
        Event::UseWholeIpad,
        Event::ApproveWholeIpad(true),
        Event::AskWholeIpad(true),
        Event::Retry,
        Event::Cancel,
        Event::EditAccount(account()),
        Event::StorageRead(Some(ios_only.clone())),
        Event::EnvReady { layout: there.clone() },
        Event::EnvReady { layout: disk(96, vec![], None) },
        Event::EnvReady { layout: disk(0, vec![], None) },
    ];
    for screen in &screens {
        for first in &unapproved {
            for second in &unapproved {
                // (Asked, then approved, then used is the approval itself.)
                let (flow, _) = steps_in(App::Installer, screen.clone(), vec![first.clone(), second.clone(), Event::EnvReady { layout: there.clone() }, Event::Continue]);
                assert!(!flow.whole_ipad, "{:?} then {first:?}, {second:?}", screen.state);
            }
        }
    }
}

#[test]
fn room_is_made_from_the_storage_the_install_system_read() {
    // "r" on the account's storage: out of the install system for the split,
    // as from "not prepared".
    let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), vec![Event::Skip, Event::ConfirmSkip]);
    let (flow, _) = into_dfu(flow);
    let (flow, _) = steps_in(App::Installer, flow, vec![seen(ipad6(), UsbMode::Install), Event::EnvReady { layout: disk(96, vec![], None) }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }));
    let (flow, e) = step(App::Installer, flow, Event::MakeRoom);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Split, seen: Some(UsbMode::Install), .. }), "{:?}", flow.state);
    assert!(e.is_empty() && flow.agreed.is_none() && !flow.agreed_holds);
}

#[test]
fn a_device_the_install_takes_whole_keeps_its_own_approval() {
    // Its own system goes in any case, after a backup, and that is always
    // asked for (11.8f): nothing agreed before stands in for it.
    let there = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let stick = Device { whole_device: true, ..ipad6() };
    let (flow, _) = steps_in(App::Installer, settling(stick.clone(), UsbMode::Installed), vec![Event::StorageRead(Some(there.clone())), Event::Skip, Event::ConfirmSkip]);
    assert!(flow.agreed.is_none(), "{:?}", flow.state);
    assert!(!settling(stick.clone(), UsbMode::Installed).erase_offered(App::Installer));
    // Nor into a disk file.
    let file = Flow { disk_install: true, ..settling(ipad6(), UsbMode::Installed) };
    let (flow, _) = steps_in(App::Installer, file, vec![Event::StorageRead(Some(there.clone())), Event::Skip, Event::ConfirmSkip]);
    assert!(flow.agreed.is_none());
    // An agreement that got there all the same approves nothing.
    let mut flow = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::StorageRead(Some(there.clone())), Event::Skip, Event::ConfirmSkip, Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6())]).0;
    assert!(flow.agreed.is_some());
    flow.disk_install = true;
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: there });
    assert!(!flow.agreed_holds && !writes(&e) && matches!(flow.state, State::CreateAccount { erase_approved: false, .. }), "{:?}", flow.state);
}

// ---- Every route's files are assets ----

/// An iPad whose data has the ramdisk route, taken only by name, in iOS.
fn with_ramdisk_route() -> Device {
    let mut device = on(ipad6(), "16.5");
    device.routes.access.insert(0, Access { named: true, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] });
    device
}

/// The terminal's program options: it recommends the ramdisk route.
fn recommending() -> Options {
    Options { recommend_named: true, wait_for_start: true, ..Options::default() }
}

/// What a frontend can't delay: after each event, exactly these fetches.
#[test]
fn every_fetch_has_its_event() {
    use Asset::*;
    let ipad = with_ramdisk_route;
    let chosen = |helper, start| Event::SetOptions(Options { helper, start, ..Options::default() });
    let board = vec![PlatformLayer, Firmware, Chain, KernelPackage, Palera1n];
    let with_ramdisk = [board.clone(), vec![Ramdisk]].concat();
    // (who, the Options at the start, the system asked in the flow, events with the fetches each brings)
    let runs: Vec<(&str, Options, bool, Vec<(Event, Vec<Asset>)>)> = vec![
        (
            "the terminal, ramdisk recommended",
            recommending(),
            false,
            vec![
                (Event::Started, vec![RootImage]),
                // The board is known: its files, the tools, the start's boot
                // files, and the helper's own.
                (seen(ipad(), UsbMode::Normal), with_ramdisk.clone()),
                // Seen again, in any mode: nothing twice.
                (seen(ipad(), UsbMode::Normal), vec![]),
                (Event::Detached { id: ipad().id }, vec![]),
                (seen(ipad(), UsbMode::Recovery), vec![]),
                // palera1n is chosen instead: its tools; the ramdisk's files are dropped.
                (chosen(Some(Helper::Palera1n), None), vec![]),
                (Event::OptionsDone, vec![Palera1n]),
                // The ramdisk again: its files with the tools.
                (chosen(Some(Helper::Ramdisk), None), vec![]),
                (Event::OptionsDone, vec![Palera1n, Ramdisk]),
                // Another start: its boot files in place of iBSS's.
                (chosen(Some(Helper::Ramdisk), Some(Start::Palera1n)), vec![]),
                (Event::OptionsDone, vec![Palera1n, Chain]),
                // Done again with nothing changed: the tools alone, as ever.
                (Event::OptionsDone, vec![Palera1n]),
            ],
        ),
        (
            "the window, the data's default",
            Options::default(),
            false,
            vec![
                (Event::Started, vec![RootImage]),
                (seen(ipad(), UsbMode::Normal), board.clone()),
                // Continue: the round for the split begins, and its overlay is built.
                (Event::Continue, vec![Overlay]),
                (Event::Detached { id: ipad().id }, vec![]),
                (dfu(ipad()), vec![]),
                // A start that didn't work: everything is kept.
                (Event::ChainFailed("no".into()), vec![]),
                (dfu(ipad()), vec![]),
            ],
        ),
        (
            "the terminal, the system asked",
            recommending(),
            true,
            vec![
                (Event::Started, vec![]),
                // The list: its first system, before any device.
                (Event::Systems(systems()), vec![RootImage]),
                (seen(ipad(), UsbMode::Normal), with_ramdisk.clone()),
                // Another row, another channel: that root in place of the one before.
                (Event::SelectSystem(1), vec![RootImage, KernelPackage]),
                (Event::SelectSystem(0), vec![RootImage, KernelPackage]),
                (Event::SetChannel(Channel::Dev), vec![RootImage, KernelPackage]),
                (Event::Continue, vec![]),
            ],
        ),
        (
            "a run that only makes room",
            Options { only_room: true, ..recommending() },
            false,
            vec![(Event::Started, vec![]), (seen(ipad(), UsbMode::Normal), vec![Palera1n, Ramdisk]), (Event::OptionsDone, vec![Palera1n])],
        ),
    ];
    for (who, options, asks_system, events) in runs {
        let mut flow = Flow { options, asks_system, ..Flow::new() };
        for (event, fetched) in events {
            let said = format!("{who}: {event:?}");
            let (next, effects) = step(App::Installer, flow, event);
            assert_eq!(fetches(&effects), fetched, "{said}");
            flow = next;
        }
    }
}

/// A screen never names a file nobody fetches: whatever a start waits for
/// is on its way, here or failed, after every event of the long runs.
#[test]
fn nothing_is_waited_for_that_was_not_started() {
    let ipad = with_ramdisk_route;
    let id = ipad().id;
    let dopamine = Options { helper: Some(Helper::Dopamine), ..Options::default() };
    let runs: Vec<(Options, Vec<Event>)> = vec![
        // Split by palera1n, then the install.
        (Options::default(), vec![Event::Started, seen(ipad(), UsbMode::Normal), Event::Continue, Event::Detached { id: id.clone() }, dfu(ipad()), Event::AssetReady(Asset::Palera1n), Event::AssetReady(Asset::Overlay), Event::IpadosReady { layout: fresh() }, Event::Approve(true), Event::Continue, Event::SplitFinished { ok: true }, Event::Continue, dfu(ipad()), Event::ChainFailed("no".into()), dfu(ipad()), Event::EnvReady { layout: installed_layout() }]),
        // The ramdisk route, chosen by the terminal's default; then palera1n instead.
        (recommending(), vec![Event::Started, seen(ipad(), UsbMode::Normal), Event::Continue, Event::Continue, Event::Detached { id: id.clone() }, dfu(ipad()), Event::ChainFailed("no".into()), Event::SetOptions(Options { helper: Some(Helper::Palera1n), ..Options::default() }), Event::OptionsDone, Event::Continue, dfu(ipad())]),
        // The ramdisk named in the Options without Done, found in DFU mode.
        (Options::default(), vec![Event::Started, dfu(ipad()), Event::SetOptions(Options { helper: Some(Helper::Ramdisk), ..Options::default() }), Event::Continue]),
        // Skipped: straight to the install system, by iBSS and by palera1n.
        (Options::default(), vec![Event::Started, seen(ipad(), UsbMode::Normal), Event::Skip, Event::ConfirmSkip, Event::Detached { id: id.clone() }, dfu(ipad())]),
        (Options { start: Some(Start::Palera1n), ..Options::default() }, vec![Event::Started, dfu(ipad()), Event::Skip, Event::ConfirmSkip]),
        // A helper app, and the round after it.
        (dopamine, vec![Event::Started, seen(ipad(), UsbMode::Normal), Event::Continue, Event::HelperInstalled, Event::IpadosReady { layout: fresh() }, Event::Approve(true), Event::Continue, Event::SplitFinished { ok: true }, Event::Continue, Event::Detached { id: id.clone() }, dfu(ipad())]),
    ];
    for app in [App::Installer, App::Launcher] {
        for (options, events) in &runs {
            let mut flow = Flow { options: options.clone(), ..Flow::new() };
            for event in events {
                let said = format!("{app:?} {event:?}");
                flow = step(app, flow, event.clone()).0;
                for asset in [flow.waiting_for(), flow.start_waits_for(), flow.downloading()].into_iter().flatten() {
                    assert_ne!(*flow.assets.get(asset), AssetState::NotStarted, "{said}: waits for {asset:?} in {:?}", flow.state);
                }
            }
        }
    }
}

#[test]
fn the_ibss_route_fetches_no_pongo_and_palera1n_no_iboot() {
    use assets::Tool;
    let found = |options: Options| steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Dfu)]).0;
    // The data puts iBSS first: its boot files and gaster, beside the
    // helper's palera1n (which is the helper's tool, not the start's).
    let ibss = found(Options { helper: Some(Helper::Dopamine), ..Options::default() });
    assert_eq!(ibss.chain(), Some(Start::Ibss));
    assert_eq!(ibss.tools(App::Installer), [Tool::Gaster], "no palera1n, no checkra1n");
    assert_eq!(ibss.assets.chain_for, Some(Some(Start::Ibss)));
    // palera1n as the start: Pongo's route, and no gaster.
    let palera1n = found(Options { helper: Some(Helper::Dopamine), start: Some(Start::Palera1n), ..Options::default() });
    assert_eq!(palera1n.chain(), Some(Start::Palera1n));
    assert_eq!(palera1n.tools(App::Installer), [Tool::Palera1n { two: false }]);
    let checkra1n = found(Options { helper: Some(Helper::Dopamine), start: Some(Start::Checkra1n), ..Options::default() });
    assert_eq!((checkra1n.chain(), checkra1n.tools(App::Installer)), (Some(Start::Checkra1n), vec![Tool::Checkra1n]));
    // Out of pwned DFU mode only iBSS starts, whatever is chosen.
    let pwned = steps_in(App::Installer, Flow { options: Options { start: Some(Start::Palera1n), ..Options::default() }, ..Flow::new() }, vec![Event::Started, seen(xr(), UsbMode::PwnedDfu)]).0;
    assert_eq!((pwned.chain(), pwned.tools(App::Installer)), (Some(Start::Ibss), vec![Tool::Gaster]));
    // The start changed and Done: the boot files are another route's.
    let (changed, e) = steps_in(App::Installer, ibss, vec![Event::SetOptions(Options { helper: Some(Helper::Dopamine), start: Some(Start::Palera1n), ..Options::default() }), Event::OptionsDone]);
    assert_eq!(fetches(&e), [Asset::Palera1n, Asset::Chain]);
    assert_eq!(changed.assets.chain_for, Some(Some(Start::Palera1n)));
    assert_eq!(changed.assets.tools_for.as_deref(), Some(&[Tool::Palera1n { two: false }][..]));
}

#[test]
fn a_failed_start_keeps_every_asset() {
    for options in [Options::default(), recommending(), Options { start: Some(Start::Palera1n), ..Options::default() }] {
        // The install system's start, and the helper's.
        for events in [vec![Event::Skip, Event::ConfirmSkip], vec![Event::Continue]] {
            let (mut flow, _) = steps_in(App::Installer, Flow { options: options.clone(), ..Flow::new() }, [vec![Event::Started, dfu(with_ramdisk_route())], events].concat());
            assert!(flow.start_under_way(), "{:?}", flow.state);
            for asset in assets::ALL {
                if *flow.assets.get(asset) == AssetState::Fetching {
                    flow.assets.set(asset, AssetState::Ready);
                }
            }
            let before = flow.assets.clone();
            let (flow, e) = step(App::Installer, flow, Event::ChainFailed("it restarted normally instead".into()));
            assert!(matches!(flow.state, State::DfuAgain { .. }));
            assert_eq!((fetches(&e), &flow.assets), (vec![], &before), "nothing fetched again, nothing forgotten");
            // Start tries again with what is here.
            let (flow, e) = step(App::Installer, flow, Event::Continue);
            assert!(flow.start_under_way() && fetches(&e).is_empty() && flow.assets == before, "{:?}", flow.state);
        }
    }
}

// ---- Quit in recovery mode ----

#[test]
fn quit_in_recovery_mode_restarts_the_device_for_a_program_whose_run_ends_there() {
    let ipad = on(ipad6(), "16.5");
    let leaving = |leaves_recovery| Flow { options: Options { leaves_recovery, wait_for_start: true, ..Options::default() }, ..Flow::new() };
    // The round for the install: Start sent it into recovery mode, where
    // the guided run waits at Ready.
    let in_recovery = |flow: Flow| steps_in(App::Installer, flow, vec![Event::Started, seen(ipad.clone(), UsbMode::Normal), Event::Skip, Event::ConfirmSkip, Event::Continue, Event::Detached { id: ipad.id.clone() }, seen(ipad6(), UsbMode::Recovery)]).0;
    let flow = in_recovery(leaving(true));
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Recovery), recovery: Some(_), .. }), "{:?}", flow.state);
    let (after, e) = step(App::Installer, flow.clone(), Event::Quit);
    assert_eq!(e, vec![Effect::RestartFromRecovery(ipad.id.clone()), Effect::Quit]);
    assert_eq!(after.state, flow.state);
    // The window's Quit leaves it as it is.
    let (_, e) = step(App::Installer, in_recovery(leaving(false)), Event::Quit);
    assert_eq!(e, vec![Effect::Quit]);
    // Found in recovery mode with nothing begun: nothing of ours put it there.
    let (found, _) = steps_in(App::Installer, leaving(true), vec![Event::Started, seen(ipad6(), UsbMode::Recovery)]);
    assert_eq!(step(App::Installer, found, Event::Quit).1, vec![Effect::Quit]);
    // In iOS, off USB, in DFU mode: nothing to restart.
    let (round, _) = steps_in(App::Installer, leaving(true), vec![Event::Started, seen(ipad.clone(), UsbMode::Normal), Event::Skip, Event::ConfirmSkip]);
    assert_eq!(step(App::Installer, round.clone(), Event::Quit).1, vec![Effect::Quit]);
    let (away, _) = steps_in(App::Installer, round, vec![Event::Continue, Event::Detached { id: ipad.id.clone() }]);
    assert_eq!(step(App::Installer, away, Event::Quit).1, vec![Effect::Quit]);
    // The run restarted it with the buttons held: it is off USB on its way
    // into DFU mode, and Quit sends nothing after it.
    let (held, _) = steps_in(App::Installer, flow, vec![Event::Continue]);
    let mut held = held;
    while held.state.recovery().is_some_and(|run| !run.phase.restarting()) {
        held = step(App::Installer, held, Event::Timeout).0;
    }
    let (held, _) = step(App::Installer, held, Event::Detached { id: ipad.id.clone() });
    assert_eq!(step(App::Installer, held, Event::Quit).1, vec![Effect::Quit]);
    // The launcher's round and `dfu enter` leave it the same way.
    let launcher = steps_in(App::Launcher, leaving(true), vec![Event::Started, seen(ipad.clone(), UsbMode::Normal), Event::Continue, Event::Continue, Event::Detached { id: ipad.id.clone() }, seen(ipad6(), UsbMode::Recovery)]).0;
    assert!(matches!(launcher.state, State::DfuAgain { seen: Some(UsbMode::Recovery), .. }), "{:?}", launcher.state);
    assert_eq!(step(App::Launcher, launcher, Event::Quit).1, vec![Effect::RestartFromRecovery(ipad.id.clone()), Effect::Quit]);
}

// ---- Which starts take any device ----

#[test]
fn the_ramdisk_route_takes_any_device_only_where_it_starts_through_pongo() {
    let ipad = with_ramdisk_route;
    let beside = beside_ipad();
    let round = |through_pongo: Option<Vec<String>>| Flow {
        state: State::DfuAgain { device: ipad(), why: Again::Prepare, seen: None, recovery: None, again: false, awaits_start: false, by_hand: false, started: false },
        options: recommending(),
        ramdisk_through_pongo: through_pongo,
        chosen: Some(ipad().id),
        beside: beside.clone(),
        ..Flow::new()
    };
    assert_eq!(round(None).helper(), Some(Helper::Ramdisk));
    // Not told which boards: every one is taken to go through Pongo.
    assert!(round(None).takes_any_device() && round(None).refusing());
    // This board's chip starts it through Pongo: the others have to go.
    let pongo = round(Some(vec!["j71b".into(), "d201".into()]));
    assert!(pongo.takes_any_device() && pongo.refusing());
    assert_eq!(pongo.in_the_way(), &beside[..]);
    // Another chip, by the patched iBSS: addressed to the device, and
    // nobody is asked to unplug anything.
    let ibss = round(Some(vec!["d201".into()]));
    assert!(!ibss.takes_any_device() && !ibss.refusing() && ibss.in_the_way().is_empty());
    // Its start goes out with the others plugged in, and is held where
    // it goes through Pongo.
    let (flow, e) = step(App::Installer, ibss, dfu(ipad()));
    assert!(e.contains(&Effect::BootIpadosWithOverlay(ipad().id)) && flow.held.is_empty(), "{e:?}");
    let (flow, e) = step(App::Installer, pongo, dfu(ipad()));
    assert!(!e.contains(&Effect::BootIpadosWithOverlay(ipad().id)) && flow.held == vec![Effect::BootIpadosWithOverlay(ipad().id)]);
    let (_, e) = step(App::Installer, flow, Event::Beside(Vec::new()));
    assert!(e.contains(&Effect::BootIpadosWithOverlay(ipad().id)));
    // palera1n's start of the helper takes any device, whatever the chip.
    let palera1n = Flow { options: Options { helper: Some(Helper::Palera1n), ..recommending() }, ..round(Some(Vec::new())) };
    assert!(palera1n.takes_any_device() && palera1n.refusing());
}

// ---- The launcher's files ----

/// `orchard launch`: nothing before the board is known (no Pongo for a
/// device iBSS starts), then what its start sends and runs, at once.
#[test]
fn the_launcher_fetches_what_its_start_sends_once_the_board_is_known() {
    use assets::Tool;
    let app = App::Launcher;
    let (flow, e) = steps(app, vec![Event::Started]);
    assert!(e.is_empty() && flow.assets.chain == AssetState::NotStarted, "{e:?}");
    // Known, in any mode: the boot files of its start and the start's tool.
    for mode in [UsbMode::Normal, UsbMode::Recovery, UsbMode::Dfu] {
        let (flow, e) = step(app, flow.clone(), seen(ipad6(), mode));
        assert_eq!(fetches(&e), [Asset::Chain, Asset::Palera1n], "{mode:?}");
        assert_eq!((flow.assets.chain_for, flow.tools(app)), (Some(Some(Start::Ibss)), vec![Tool::Gaster]));
        // Nothing of an install.
        assert_eq!(flow.assets.platform_layer, AssetState::NotStarted);
        // The start waits for exactly these.
        let (flow, _) = steps_in(app, flow, vec![Event::Continue, dfu(ipad6())]);
        if matches!(flow.state, State::Launching { .. }) {
            assert_eq!(flow.start_waits_for(), Some(Asset::Palera1n));
        }
    }
    // Another start chosen and Done: Pongo's files in place of iBSS's.
    let (flow, _) = step(app, flow, seen(ipad6(), UsbMode::Dfu));
    let (flow, e) = steps_in(app, flow, vec![Event::SetOptions(Options { start: Some(Start::Palera1n), ..Options::default() }), Event::OptionsDone]);
    assert_eq!(fetches(&e), [Asset::Palera1n, Asset::Chain]);
    assert_eq!((flow.assets.chain_for, flow.tools(app)), (Some(Some(Start::Palera1n)), vec![Tool::Palera1n { two: false }]));
    // The same unit turns out to be another board: that board's files.
    let (flow, _) = steps(app, vec![Event::Started, seen(ipad6(), UsbMode::Normal)]);
    let (_, e) = step(app, flow, seen(Device { board: "j72b".into(), ..ipad6() }, UsbMode::Dfu));
    assert_eq!(fetches(&e), [Asset::Chain]);
    // The window, started on a device in DFU mode (the launcher's flow
    // until Install is chosen), fetches the same boot files once.
    let (flow, e) = one_app(vec![dfu(ipad6())]);
    assert_eq!(fetches(&e).iter().filter(|a| **a == Asset::Chain).count(), 1);
    assert_eq!(flow.assets.chain_for, Some(Some(Start::Ibss)));
}

// ---- A sighting that changes the route ----

#[test]
fn a_sighting_that_changes_the_route_fetches_what_the_start_then_needs() {
    use assets::Tool;
    let ipad = || on(ipad6(), "16.5");
    let palera1n = Tool::Palera1n { two: false };
    for app in [App::Installer, App::Launcher] {
        // palera1n is chosen as the start; the device turns up in pwned DFU
        // mode, from where only iBSS starts it: gaster and iBSS's boot
        // files, at that sighting.
        let options = Options { start: Some(Start::Palera1n), helper: Some(Helper::Dopamine), ..Options::default() };
        let (flow, _) = steps_in(app, Flow { options, ..Flow::new() }, vec![Event::Started, seen(ipad(), UsbMode::Dfu)]);
        assert_eq!((flow.chain(), flow.tools(app)), (Some(Start::Palera1n), vec![palera1n]), "{app:?}");
        let (pwned, e) = step(app, flow, seen(ipad(), UsbMode::PwnedDfu));
        assert_eq!(fetches(&e), [Asset::Palera1n, Asset::Chain], "{app:?}");
        assert_eq!((pwned.chain(), pwned.tools(app)), (Some(Start::Ibss), vec![Tool::Gaster]));
        assert_eq!((pwned.assets.chain_for, pwned.assets.tools_for.clone()), (Some(Some(Start::Ibss)), Some(vec![Tool::Gaster])));
        // Seen there again: nothing twice.
        let (pwned, e) = step(app, pwned, seen(ipad(), UsbMode::PwnedDfu));
        assert!(fetches(&e).is_empty());
        // Back in plain DFU mode, palera1n starts it again.
        let (flow, e) = step(app, pwned, seen(ipad(), UsbMode::Dfu));
        assert_eq!(fetches(&e), [Asset::Palera1n, Asset::Chain]);
        assert_eq!(flow.assets.chain_for, Some(Some(Start::Palera1n)));
    }
    let app = App::Installer;
    // It says which iOS it runs, and another helper fits that: its tool.
    let (flow, _) = steps(app, vec![Event::Started, dfu(ipad6())]);
    assert_eq!(flow.tools(app), [palera1n, Tool::Gaster]);
    let (flow, e) = step(app, flow, seen(on(ipad6(), "13.5"), UsbMode::Normal));
    assert_eq!(fetches(&e), [Asset::Palera1n]);
    assert_eq!((flow.helper(), flow.tools(app)), (Some(Helper::Amethyst), vec![Tool::Amethyst, Tool::Gaster]));
    // A helper app's host is for a running iOS alone: on its way through
    // recovery mode the device has no use for it, and it is fetched again
    // once iOS runs.
    let (flow, e) = step(app, flow, seen(ipad6(), UsbMode::Recovery));
    assert_eq!((fetches(&e), flow.tools(app)), (vec![Asset::Palera1n], vec![Tool::Gaster]));
    let (flow, e) = step(app, flow, seen(ipad6(), UsbMode::Normal));
    assert_eq!((fetches(&e), flow.tools(app)), (vec![Asset::Palera1n], vec![Tool::Amethyst, Tool::Gaster]));
    // The ramdisk recommended: its files go with the helper the version brings.
    let (flow, e) = steps_in(app, Flow { options: recommending(), ..Flow::new() }, vec![Event::Started, seen(with_ramdisk_route(), UsbMode::Normal)]);
    assert!(fetches(&e).contains(&Asset::Ramdisk));
    let (flow, _) = steps_in(app, flow, vec![Event::SetOptions(Options { helper: Some(Helper::Palera1n), ..Options::default() }), Event::OptionsDone]);
    assert_eq!(flow.assets.ramdisk, AssetState::NotStarted);
    // A choice in the Options that wasn't closed with Done is not fetched
    // by a sighting that changes nothing.
    let (flow, _) = step(app, flow, Event::SetOptions(Options { helper: Some(Helper::Dopamine), ..Options::default() }));
    let (flow, e) = step(app, flow, seen(with_ramdisk_route(), UsbMode::Normal));
    assert!(fetches(&e).is_empty(), "{e:?}");
    // Another device in place of the first: what starts that one.
    let (flow, _) = steps_in(app, flow, vec![Event::Detached { id: ipad6().id }]);
    let (flow, e) = step(app, flow, seen(xr(), UsbMode::Normal));
    assert_eq!(flow.tools(app), [Tool::Dopamine, Tool::Gaster]);
    assert_eq!(fetches(&e).iter().filter(|a| **a == Asset::Palera1n).count(), 1, "{e:?}");
    assert_eq!(fetches(&e).iter().filter(|a| **a == Asset::Chain).count(), 1, "{e:?}");
}

// ---- The safety review of the erases (its proofs, turned round) ----
//
// An approval is bound to the device, the layout as read and what goes,
// and is void when any of them changes or the start begins again from a
// choice. The worker is handed the approval itself (`Flow::approval`).

/// Review 1. "Erase iPadOS" agreed and held; the person starts over and
/// then chooses "install on the storage as it is": the whole disk is no
/// longer approved, the worker is handed nothing, and nothing is written.
#[test]
fn review_1_starting_over_or_trying_again_voids_the_whole_disk() {
    let held = || {
        let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found());
        let (flow, _) = into_dfu(flow);
        let (flow, _) = step(App::Installer, flow, Event::EnvReady { layout: disk(128, vec![], None) });
        assert!(flow.whole_ipad && matches!(flow.state, State::CreateAccount { env: None, .. }));
        let handed = flow.approval.as_deref().expect("the worker is handed what was approved");
        assert_eq!((&handed.device, &handed.whole, &handed.place), (&ipad6().id, &Some(agreed::Whole { ipados_gb: None, outside: vec![] }), &None));
        flow
    };
    // The second reading is slow: "Start over".
    let (flow, _) = steps_in(App::Installer, held(), vec![Event::Timeout, Event::Retry]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Dfu, .. }), "{:?}", flow.state);
    assert!(!flow.whole_ipad && flow.approval.is_none(), "a start from a choice: nothing is approved any more");
    // Now: install beside iPadOS, as it is.
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::Skip, Event::ConfirmSkip]);
    assert!(e.contains(&Effect::BootInstallEnv(ipad6().id)) && !flow.whole_ipad && flow.approval.is_none());
    // The worker, told nothing of a whole disk, reads it as it is: no room.
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: disk(128, vec![], None) });
    assert!(matches!(flow.state, State::NotPrepared { .. }) && !writes(&e) && !flow.whole_ipad && flow.approval.is_none(), "{:?}", flow.state);
    // Even a reading of all room would be written as what it is, never as
    // an erase: the worker plans one only from an approval that names it.
    let (flow, _) = steps_in(App::Installer, held(), vec![Event::Timeout, Event::Retry, Event::Skip, Event::ConfirmSkip, Event::EnvReady { layout: disk(0, vec![], None) }]);
    assert!(!flow.whole_ipad && flow.approval.as_deref().is_some_and(|a| a.whole.is_none()));
    // An install that failed and is tried again: asked again, too.
    let (flow, _) = steps_in(App::Installer, held(), vec![Event::EnvReady { layout: disk(0, vec![], None) }, Event::InstallFinished { ok: false }]);
    assert!(matches!(flow.state, State::InstallFailed { .. }) && flow.whole_ipad, "it still says what may have happened");
    let (flow, _) = step(App::Installer, flow, Event::Retry);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Retry, .. }), "{:?}", flow.state);
    assert!(!flow.whole_ipad && flow.approval.is_none());
    // A start that failed is no choice: the same approval goes on.
    let (flow, _) = steps_in(App::Installer, held(), vec![Event::ChainFailed("no".into())]);
    assert!(flow.whole_ipad && flow.approval.as_deref().is_some_and(|a| a.whole.is_some()));
}

/// Review 2. An agreed place holds and its erase is approved. A second
/// reading with another layout has no approval: Install asks.
#[test]
fn review_2_an_erase_is_approved_for_the_layout_it_was_given_on() {
    let there = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let (flow, _) = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::StorageRead(Some(there.clone())), Event::Skip, Event::ConfirmSkip]);
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6()), Event::EnvReady { layout: there.clone() }]);
    assert!(matches!(flow.state, State::CreateAccount { erase_approved: true, .. }));
    assert_eq!(flow.approval.as_deref().and_then(|a| a.place.as_ref()), Some(&there), "the worker writes on this reading alone");
    let fedora = Layout { outside: vec![part("BOOT", 1), part("Fedora", 31)], ..there.clone() };
    for between in [vec![], vec![Event::Detached { id: ipad6().id }, seen(ipad6(), UsbMode::Install)]] {
        let (flow, _) = steps_in(App::Installer, flow.clone(), between);
        let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: fedora.clone() });
        assert!(matches!(&flow.state, State::CreateAccount { env: Some(l), erase_approved: false, .. } if l.erased()[0].name == "Fedora"), "{:?}", flow.state);
        assert!(!writes(&e) && flow.approval.is_none());
        let (flow, e) = steps_in(App::Installer, flow, vec![Event::EditAccount(account()), Event::Continue]);
        assert!(matches!(flow.state, State::ConfirmErase { approved: false, .. }) && !writes(&e), "Fedora is asked for: {:?}", flow.state);
        // Asked, and read again as something else meanwhile: asked anew.
        let (flow, e) = steps_in(App::Installer, flow, vec![Event::EnvReady { layout: there.clone() }, Event::Approve(true), Event::Continue]);
        assert!(!writes(&e) || flow.approval.as_deref().and_then(|a| a.place.as_ref()) == Some(&there), "{:?}", flow.state);
    }
    // The same reading again keeps its approval.
    let (flow, e) = step(App::Installer, flow, Event::EnvReady { layout: there.clone() });
    assert!(matches!(flow.state, State::CreateAccount { erase_approved: true, .. }) && e == vec![Effect::PrepareInstall]);
}

/// Review 3. Another unit's install system on USB: its reading names it,
/// and is nothing to the agreement made for this device.
#[test]
fn review_3_a_reading_is_its_devices() {
    let other = Device { id: DeviceId("0xFFFF".into()), ..ipad6() };
    let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found());
    let (flow, _) = into_dfu(flow);
    let (flow, _) = step(App::Installer, flow, seen(other.clone(), UsbMode::Install));
    assert!(matches!(&flow.state, State::CreateAccount { device, env: None, .. } if device.id == ipad6().id) && flow.agreed.is_some());
    let before = flow.clone();
    let (flow, e) = step(App::Installer, flow, Event::EnvRead { device: other.id.clone(), layout: disk(128, vec![], None) });
    assert!(e.is_empty() && flow == before, "the other unit's storage changes nothing");
    // Its own reading is held against it.
    let (flow, _) = step(App::Installer, flow, Event::EnvRead { device: ipad6().id, layout: disk(128, vec![], None) });
    assert!(flow.whole_ipad && flow.approval.as_deref().is_some_and(|a| a.device == ipad6().id));
    // The window's flow likewise (nothing agreed, no new screen): a reading
    // of another unit prepares nothing.
    let (flow, _) = steps(App::Installer, vec![Event::Started, dfu(ipad6()), Event::Skip, Event::ConfirmSkip]);
    let (flow, e) = step(App::Installer, flow, Event::EnvRead { device: other.id, layout: installed_layout() });
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && e.is_empty() && !flow.write_waiting);
}

/// Review 4. A reading of one running Linux that arrives late is not the
/// next one's.
#[test]
fn review_4_a_storage_reading_is_its_devices() {
    let a = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let b = Device { id: DeviceId("0xFFFF".into()), ..ipad6() };
    let (flow, e) = steps_in(App::Installer, settling(ipad6(), UsbMode::Installed), vec![Event::Detached { id: ipad6().id }, seen(b.clone(), UsbMode::Installed)]);
    assert!(e.contains(&Effect::ReadStorage(b.id.clone())) && flow.reading_storage);
    let own = disk(64, vec![], None);
    let (flow, _) = steps_in(App::Installer, flow, vec![Event::StorageOf { device: ipad6().id, layout: Some(a) }]);
    assert!(flow.storage.is_none() && flow.reading_storage, "the first unit's storage is not the second's");
    let (flow, _) = step(App::Installer, flow, Event::StorageOf { device: b.id.clone(), layout: Some(own.clone()) });
    assert_eq!(flow.storage, Some(own));
    let (flow, _) = steps_in(App::Installer, flow, erase_from_found());
    assert!(matches!(&flow.agreed, Some(agreed::Agreement { device, agreed: agreed::Agreed::Whole(w) }) if *device == b.id && w.ipados_gb == Some(64)));
}

/// Review 5. A run that only makes room installs from nowhere.
#[test]
fn review_5_a_run_that_only_makes_room_never_installs() {
    for (mode, from_proxy) in [(UsbMode::PwnedDfu, false), (UsbMode::M1n1, true), (UsbMode::Install, false), (UsbMode::Dfu, false), (UsbMode::Normal, false)] {
        let options = Options { only_room: true, from_proxy, ..Options::default() };
        let (mut flow, _) = steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started, seen(on(ipad6(), "16.5"), mode)]);
        for asset in assets::ALL {
            flow.assets.set(asset, AssetState::Ready);
        }
        let State::Found { device, .. } = &flow.state else { panic!("{:?}", flow.state) };
        let view = rules::found(App::Installer, &flow.options, device, mode, false);
        assert!(view.next != rules::Next::Install && !view.can_skip, "{mode:?}");
        let events = vec![Event::Continue, Event::Skip, Event::ConfirmSkip, Event::EnvReady { layout: disk(96, vec![], None) }, Event::AccountNeeded, Event::Reconnected { stream_incomplete: true }, Event::EditAccount(account()), Event::Continue];
        let (flow, e) = steps_in(App::Installer, flow, events);
        assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_) | Effect::PrepareInstall | Effect::StartInstall(_) | Effect::RestartStream)), "{mode:?}: {e:?}");
        assert!(!matches!(flow.state, State::Installing { .. } | State::CreateAccount { .. }) && flow.approval.is_none(), "{mode:?}: {:?}", flow.state);
    }
    // From pwned DFU mode it makes room the way it does: restarted for the helper.
    let (flow, _) = steps_in(App::Installer, Flow { options: Options { only_room: true, ..Options::default() }, ..Flow::new() }, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::PwnedDfu), Event::MakeRoom]);
    assert!(matches!(flow.state, State::Found { restart: true, .. }));
    // A 32-bit board never gets back into pwned DFU mode by itself: the
    // ramdisk route starts from where it is, whatever its iOS.
    let routes = Routes { access: vec![Access { named: true, helper: Helper::Ramdisk, versions: vec![(v("1.0"), Some(v("10.2.1")))] }], boot: vec![Start::Ibss], kdfu: false, from_dfu: false };
    let phone = Device { arm: true, routes, ..ipad6() };
    let options = Options { only_room: true, helper: Some(Helper::Ramdisk), ..Options::default() };
    let view = rules::found(App::Installer, &options, &phone, UsbMode::PwnedDfu, false);
    assert_eq!((view.next, view.can_continue, view.can_make_room), (rules::Next::RoomFromDfu, true, false));
    let (flow, e) = steps_in(App::Installer, Flow { options: options.clone(), ..Flow::new() }, vec![Event::Started, seen(phone.clone(), UsbMode::PwnedDfu), Event::Continue]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }) && e.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))) && !e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{:?}: {e:?}", flow.state);
    // Running iOS, it is never restarted into recovery mode for it: the
    // user's board takes it into pwned DFU mode, and the ramdisk follows.
    let ios = on(phone.clone(), "9.3.6");
    let stick = Options { kloader: false, ..options.clone() };
    for (options, ios) in [(options.clone(), ios.clone()), (stick.clone(), Device { routes: Routes { kdfu: true, ..ios.routes.clone() }, ..ios.clone() })] {
        let (flow, e) = steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started, seen(ios.clone(), UsbMode::Normal), Event::Continue]);
        assert!(matches!(flow.state, State::WaitPwned { why: Again::Prepare, failed: 0, left: false, .. }) && !e.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::EnterKdfu { .. })), "{:?}: {e:?}", flow.state);
        let (flow, e) = steps_in(App::Installer, flow, vec![Event::Detached { id: ios.id.clone() }, seen(ios.clone(), UsbMode::PwnedDfu)]);
        assert!(matches!(flow.state, State::WaitingForIpados { .. }) && e.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))) && !e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{:?}: {e:?}", flow.state);
    }
    // Where its own iOS takes it into kDFU and the Options allow it, that
    // is the way there; the ramdisk follows, never the install.
    let jailbroken = Device { routes: Routes { kdfu: true, ..ios.routes.clone() }, ..ios.clone() };
    let (flow, e) = steps_in(App::Installer, Flow { options: options.clone(), ..Flow::new() }, vec![Event::Started, seen(jailbroken.clone(), UsbMode::Normal), Event::Continue]);
    assert!(matches!(flow.state, State::EnteringKdfu { why: Again::Prepare, .. }), "{:?}", flow.state);
    assert!(e.contains(&Effect::EnterKdfu { id: jailbroken.id.clone(), password: None }) && !e.iter().any(|e| matches!(e, Effect::EnterRecovery(_))), "{e:?}");
    let (flow, e) = steps_in(App::Installer, flow, vec![Event::KdfuLaunched, Event::Detached { id: jailbroken.id.clone() }, seen(jailbroken.clone(), UsbMode::PwnedDfu)]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }) && e.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))) && !e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{:?}: {e:?}", flow.state);
    // An install makes room the same way first (Continue), on both ways in.
    let installs = Options { only_room: false, ..options.clone() };
    let (flow, _) = steps_in(App::Installer, Flow { options: installs.clone(), ..Flow::new() }, vec![Event::Started, seen(jailbroken.clone(), UsbMode::Normal), Event::Continue]);
    assert!(matches!(flow.state, State::EnteringKdfu { why: Again::Prepare, .. }), "{:?}", flow.state);
    // An install from there is the install, as before.
    assert_eq!(rules::found(App::Installer, &Options { only_room: false, ..options }, &phone, UsbMode::PwnedDfu, false).next, rules::Next::Install);
}

/// Review 6. A cancel's answer that comes late ends nothing but the
/// resize it was asked of.
#[test]
fn review_6_a_late_cancelled_ends_no_other_resize() {
    let splitting = || steps_in(App::Installer, split_flow(fresh()), vec![Event::SetIpadosBytes(60 * GB), Event::Approve(true), Event::Continue]).0;
    // The first resize was cancelled and ended by itself; a second one runs.
    let (second, _) = steps_in(App::Installer, splitting(), vec![Event::CancelSplit, Event::SplitFinished { ok: false }, Event::IpadosReady { layout: fresh() }, Event::SetIpadosBytes(70 * GB), Event::Approve(true), Event::Continue]);
    assert!(matches!(second.state, State::Splitting { .. }) && !second.split_cancelling, "{:?}", second.state);
    let (after, e) = step(App::Installer, second.clone(), Event::SplitCancelled);
    assert!(e.is_empty() && after == second, "the second resize goes on");
    // The one it was asked of ends, with why.
    let (flow, _) = steps_in(App::Installer, splitting(), vec![Event::CancelSplit, Event::SplitCancelled]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }));
    assert_eq!(flow.split_problem.as_deref(), Some(SPLIT_CANCELLED));
    // Nobody asked: nothing ends.
    let (flow, _) = step(App::Installer, splitting(), Event::SplitCancelled);
    assert!(matches!(flow.state, State::Splitting { .. }) && flow.split_problem.is_none());
}

/// What is approved on a screen is bound to what that screen showed, and
/// the worker is handed exactly that.
#[test]
fn an_approval_names_the_device_the_layout_and_what_goes() {
    use agreed::Whole;
    // "Use the whole iPad" on the split screen: the split's reading, by size.
    let (flow, _) = steps_in(App::Installer, split_flow(split_before()), vec![Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
    assert!(flow.whole_ipad);
    let handed = flow.approval.as_deref().unwrap();
    assert_eq!((&handed.device, &handed.place), (&ipad6().id, &None));
    assert_eq!(handed.whole, Some(Whole { ipados_gb: Some(64), outside: vec![(String::new(), 1), (String::new(), 63)] }));
    // The worker holds its own reading against it: the same disk, whatever
    // it calls the partitions; not one more, not another size.
    let named = handed.whole.clone().unwrap();
    assert!(named.holds(&disk(64, vec![part("BOOT", 1), part("Omarchy A", 63)], Some(1))));
    assert!(!named.holds(&disk(64, vec![part("BOOT", 1), part("Omarchy A", 40), part("Data", 23)], Some(1))));
    assert!(!named.holds(&disk(96, vec![part("BOOT", 1), part("Omarchy A", 31)], Some(1))));
    // It read another disk and says so with a plain reading: void, asked.
    let (flow, _) = steps_in(App::Installer, flow, vec![dfu(ipad6())]);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && flow.whole_ipad, "{:?}", flow.state);
    let other = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let (refused, e) = step(App::Installer, flow.clone(), Event::EnvReady { layout: other });
    assert!(!refused.whole_ipad && refused.approval.is_none() && refused.storage_changed && !writes(&e));
    // The disk as named: all room, and the writes are for that reading.
    let room = disk(0, vec![], None);
    let (flow, _) = step(App::Installer, flow, Event::EnvReady { layout: room.clone() });
    let handed = flow.approval.as_deref().unwrap();
    assert!(flow.whole_ipad && handed.whole.is_some() && (flow.write_waiting || handed.place == Some(room.clone())));
    // "Erase iPadOS" in the install system: that reading, by name.
    let shown = disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1));
    let (flow, _) = steps_in(App::Installer, steps(App::Installer, vec![Event::Started, seen(ipad6(), UsbMode::Install)]).0, vec![Event::EnvReady { layout: shown.clone() }, Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
    assert_eq!(flow.approval.as_deref().and_then(|a| a.whole.clone()), Some(Whole { ipados_gb: Some(96), outside: vec![("BOOT".into(), 1), ("Debian".into(), 31)] }));
    // An erase asked on the form: the layout it was asked on.
    let (flow, e) = steps_in(App::Installer, steps(App::Installer, vec![Event::Started, seen(ipad6(), UsbMode::Install)]).0, vec![Event::EnvReady { layout: shown.clone() }, Event::EditAccount(account()), Event::Continue, Event::Approve(true), Event::Continue]);
    assert!(matches!(flow.state, State::Installing { .. }), "{:?}", flow.state);
    assert!(writes(&e) || flow.write_waiting);
    assert_eq!(flow.approval.as_deref().map(|a| (&a.device, &a.whole, a.place.as_ref())), Some((&ipad6().id, &None, Some(&shown))));
}

/// Recheck 1. "Erase iPadOS" approved in the install system, then "Start
/// over" before the all-room reading arrives: the approval is void, and
/// the reading that was made under it is nobody's. The worker, told that
/// the approval is gone, reads the disk again as it is.
#[test]
fn recheck_1_a_whole_reading_is_taken_only_under_its_approval() {
    let read = |layout: Layout| Event::EnvRead { device: ipad6().id, layout };
    let whole = |layout: Layout| Event::EnvReadWhole { device: ipad6().id, layout };
    let (mut flow, _) = steps(App::Installer, vec![Event::Started, seen(ipad6(), UsbMode::Install)]);
    for asset in assets::ALL {
        flow.assets.set(asset, AssetState::Ready);
    }
    let (flow, _) = step(App::Installer, flow, read(disk(96, vec![], None)));
    let (approved, _) = steps_in(App::Installer, flow, erase_from_found());
    assert!(approved.whole_ipad && approved.approval.as_ref().is_some_and(|a| a.whole.is_some()));
    assert!(matches!(approved.state, State::CreateAccount { env: None, .. }));
    let (flow, _) = steps_in(App::Installer, approved.clone(), vec![Event::Timeout, Event::Retry]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Install, .. }) && !flow.whole_ipad && flow.approval.is_none(), "start over: void");
    // The all-room reading made under the approval arrives late: dropped.
    let all_room = disk(0, vec![], None);
    let before = flow.clone();
    let (flow, e) = step(App::Installer, flow, whole(all_room.clone()));
    assert!(e.is_empty() && flow == before, "nothing is prepared on it, nothing approved");
    // The worker's reading of the disk as it is: asked as ever.
    let (flow, e) = step(App::Installer, flow, read(disk(96, vec![], None)));
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }) && !flow.whole_ipad);
    assert!(e == vec![Effect::PrepareInstall] && flow.approval.as_deref().is_some_and(|a| a.whole.is_none()), "beside iOS, which stays");
    // Under the approval it is taken, and the writes are for it.
    let (flow, e) = step(App::Installer, approved.clone(), whole(all_room.clone()));
    assert_eq!(e, vec![Effect::PrepareInstall]);
    assert_eq!(flow.approval.as_deref().map(|a| (a.whole.is_some(), a.place.as_ref())), Some((true, Some(&all_room))));
    // For another device never.
    let (flow, e) = step(App::Installer, approved.clone(), Event::EnvReadWhole { device: ipad7().id, layout: all_room.clone() });
    assert!(e.is_empty() && flow == approved);
    // The variant: an agreement held on the first plain reading, and the
    // same plain reading comes once more before the all-room one. It
    // changes nothing: not void, not taken as a place.
    let (agreed, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found());
    let (agreed, _) = into_dfu(agreed);
    let plain = disk(128, vec![], None);
    let (held, _) = step(App::Installer, agreed, read(plain.clone()));
    assert!(held.whole_ipad);
    let (again, e) = step(App::Installer, held.clone(), read(plain));
    assert!(e.is_empty() && again == held, "a duplicate of the reading that held");
    // Another plain reading than was named: void, asked, nothing written.
    let (other, e) = step(App::Installer, held.clone(), read(disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1))));
    assert!(!other.whole_ipad && other.approval.is_none() && other.storage_changed && !writes(&e));
    // ... and the all-room reading made before that is dropped then too.
    let before = other.clone();
    let (other, e) = step(App::Installer, other, whole(all_room));
    assert!(e.is_empty() && other == before);
}

/// Recheck 2. Install pressed while the files are still on their way: the
/// approval stays the one Install was pressed on until the writes go out,
/// in any program.
#[test]
fn recheck_2_install_pressed_while_downloading_keeps_its_approval() {
    let l = disk(96, vec![], None);
    for settles in [false, true] {
        let options = Options { settles_storage: settles, ..Options::default() };
        let (flow, _) = steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started, seen(ipad6(), UsbMode::Install), Event::EnvRead { device: ipad6().id, layout: l.clone() }]);
        let (mut flow, e) = steps_in(App::Installer, flow, vec![Event::EditAccount(account()), Event::Continue]);
        assert!(e.is_empty() && flow.write_waiting && flow.start_waiting.is_some());
        assert_eq!(flow.approval.as_ref().and_then(|a| a.place.clone()), Some(l.clone()), "approved as Install was pressed");
        let mut sent = Vec::new();
        for asset in assets::ALL {
            // Whatever else happens meanwhile.
            flow = steps_in(App::Installer, flow, vec![Event::InstallProgress(0), Event::HeldBack(false)]).0;
            let (next, e) = step(App::Installer, flow, Event::AssetReady(asset));
            if writes(&e) {
                assert_eq!(next.approval.as_ref().and_then(|a| a.place.clone()), Some(l.clone()), "handed to the worker with the writes");
            }
            flow = next;
            sent.extend(e);
        }
        assert!(sent.contains(&Effect::PrepareInstall) && sent.contains(&Effect::StartInstall(account())));
        assert_eq!(flow.approval.as_ref().map(|a| (a.device.clone(), a.place.clone())), Some((ipad6().id, Some(l.clone()))), "and while it installs");
    }
}

/// Recheck 3. A failed whole-disk install: Try again and DFU mode by hand
/// both start from a choice.
#[test]
fn recheck_3_whatever_leaves_a_failed_install_voids_its_approval() {
    let read = |layout: Layout| Event::EnvRead { device: ipad6().id, layout };
    let (flow, _) = steps_in(App::Installer, settling(on(ipad6(), "16.5"), UsbMode::Normal), erase_from_found());
    let (flow, _) = into_dfu(flow);
    let (failed, _) = steps_in(App::Installer, flow, vec![read(disk(128, vec![], None)), Event::EnvReadWhole { device: ipad6().id, layout: disk(0, vec![], None) }, Event::InstallFinished { ok: false }]);
    assert!(matches!(failed.state, State::InstallFailed { .. }) && failed.whole_ipad);
    let (again, _) = step(App::Installer, failed.clone(), Event::Retry);
    assert!(!again.whole_ipad && again.approval.is_none());
    for mode in [UsbMode::Dfu, UsbMode::PwnedDfu] {
        let (by_hand, e) = step(App::Installer, failed.clone(), seen(ipad6(), mode));
        assert!(e.contains(&Effect::BootInstallEnv(ipad6().id)));
        assert!(!by_hand.whole_ipad && by_hand.approval.is_none(), "{mode:?}");
        // Its storage is then asked as it is.
        let (asked, e) = step(App::Installer, by_hand, read(disk(128, vec![], None)));
        assert!(matches!(asked.state, State::NotPrepared { .. }) && !writes(&e));
    }
}

/// Recheck 4. The resize is bound like the install: the companion is
/// handed the device and the layout that was confirmed, and a layout
/// names its device.
#[test]
fn recheck_4_a_split_is_confirmed_for_a_device_and_a_layout() {
    use agreed::SplitApproval;
    let handed = |flow: &Flow| flow.split_approval.as_deref().cloned();
    // Nothing before it is confirmed.
    assert_eq!(handed(&split_flow(fresh())), None);
    // In whole GB and in bytes: the layout the screen showed.
    for size in [Event::SetOmarchySize(40), Event::SetIpadosBytes(60 * GB)] {
        let (flow, e) = steps_in(App::Installer, split_flow(fresh()), vec![size, Event::Approve(true), Event::Continue]);
        assert!(e.iter().any(|e| matches!(e, Effect::StartSplit { .. } | Effect::Resize { .. })));
        assert_eq!(handed(&flow), Some(SplitApproval { device: ipad6().id, layout: Some(fresh()) }));
        // While it splits; gone with the split's screens.
        let (flow, _) = step(App::Installer, flow, Event::SplitFinished { ok: true });
        assert_eq!(handed(&flow), None);
    }
    // Partitions that go: confirmed with the layout that lists them.
    let (flow, _) = steps_in(App::Installer, split_flow(split_before()), vec![Event::Approve(true), Event::Continue, Event::Continue]);
    assert_eq!(handed(&flow), Some(SplitApproval { device: ipad6().id, layout: Some(split_before()) }));
    // A snapshot's removal: the layout that has it; the resize after it:
    // the layout read without it.
    let (flow, _) = steps_in(App::Installer, split_flow(held_layout()), vec![Event::MarkSnapshot(true), Event::SetIpadosBytes(30 * GB), Event::Approve(true), Event::Continue]);
    assert_eq!(handed(&flow), Some(SplitApproval { device: ipad6().id, layout: Some(held_layout()) }));
    let freed = Layout { ipados_floor_gb: 0, ipados_used_gb: 1, snapshot: None, ..held_layout() };
    let (flow, e) = step(App::Installer, flow, Event::IpadosRead { device: ipad6().id, layout: freed.clone() });
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 30 * GB }]);
    assert_eq!(handed(&flow), Some(SplitApproval { device: ipad6().id, layout: Some(freed) }));
    // A layout of another unit's helper changes nothing: not the screen,
    // not the suggestion, not what was approved.
    let chosen = steps_in(App::Installer, split_flow(fresh()), vec![Event::SetOmarchySize(40), Event::Approve(true)]).0;
    let (flow, e) = step(App::Installer, chosen.clone(), Event::IpadosRead { device: ipad7().id, layout: split_before() });
    assert!(e.is_empty() && flow == chosen);
    // Its own, read anew, starts over unconfirmed.
    let (flow, _) = step(App::Installer, chosen, Event::IpadosRead { device: ipad6().id, layout: split_before() });
    assert!(matches!(&flow.state, State::ChooseSplit { layout, approved: false, .. } if *layout == split_before()) && handed(&flow).is_none());
}

/// Over random sequences of everything a frontend and USB can send, with
/// two devices, disks that change, files that are slow, and the install's
/// worker as a model with its own state (the approval it was last handed,
/// readings made under it that arrive late, twice, or after it was
/// withdrawn): nothing goes from a disk that a person didn't approve for
/// that device, and an install that was approved isn't refused.
#[test]
fn nothing_is_written_or_erased_that_was_not_shown_and_approved() {
    use agreed::{Agreed, Approval, Whole};
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn of<T: Clone>(&mut self, from: &[T]) -> T {
            from[(self.next() % from.len() as u64) as usize].clone()
        }
    }
    // The worker's rules, as runtime/install.rs has them (may_take_whole,
    // derive, may_write), on the flow's layouts. What it reads of `truth`
    // under the approval it holds: all room only as named, for its device.
    fn reads(held: Option<&Approval>, device: &DeviceId, truth: &Layout) -> (Layout, bool) {
        let named = held.filter(|a| a.device == *device).and_then(|a| a.whole.as_ref());
        match named.is_some_and(|named| named.holds(truth)) {
            true => (disk(0, vec![], None), true),
            false => (truth.clone(), false),
        }
    }
    // What it writes on: what it reads right now under the approval it
    // holds right now, and only if that is the layout approved.
    fn writes_on(held: Option<&Approval>, device: &DeviceId, truth: &Layout) -> Option<(Layout, bool)> {
        let (layout, whole) = reads(held, device, truth);
        held.is_some_and(|a| a.device == *device && a.place.as_ref() == Some(&layout)).then_some((layout, whole))
    }
    let devices = [on(ipad6(), "16.5"), on(ipad7(), "16.5")];
    let disks = [
        disk(128, vec![], None),
        disk(96, vec![], None),
        disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1)),
        disk(96, vec![part("BOOT", 1), part("Fedora", 31)], Some(1)),
        disk(64, vec![part("BOOT", 1), part("Debian", 20), part("Data", 43)], Some(1)),
        disk(0, vec![], None),
        Layout { goes: None, ..disk(96, vec![part("BOOT", 1), part("Debian", 31)], Some(1)) },
    ];
    let modes = [UsbMode::Normal, UsbMode::Dfu, UsbMode::PwnedDfu, UsbMode::Recovery, UsbMode::Install, UsbMode::Install, UsbMode::Installed];
    let (mut written, mut erased_whole, mut refused, mut waited, mut late) = (0, 0, 0, 0, 0);
    for seed in 1..=600u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let options = Options { settles_storage: seed % 2 == 0, restart_linux: seed % 2 == 0, wait_for_start: seed % 3 == 0, only_room: seed % 29 == 0, ..Options::default() };
        let (only_room, slow_files) = (options.only_room, seed % 4 == 1 || seed % 5 == 1);
        let (mut flow, _) = steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started]);
        // The disks as they really are.
        let mut truth: std::collections::BTreeMap<String, Layout> = devices.iter().map(|d| (d.id.0.clone(), rng.of(&disks))).collect();
        // The worker: the approval it was last handed, the device it is
        // open on, the readings it made that are still on their way.
        let mut held: Option<Approval> = None;
        let mut open: Option<DeviceId> = None;
        let mut on_their_way: Vec<Event> = Vec::new();
        // What a person approved: an erase on a form's reading, a place on
        // a running Linux's reading, the whole disk with what was named.
        let mut erase: Option<(DeviceId, Layout)> = None;
        let mut place: Option<(DeviceId, Agreed)> = None;
        let mut whole: Option<(DeviceId, Whole, bool)> = None;
        // The layout Install was pressed on, while it installs.
        let mut pressed_on: Option<Layout> = None;
        let mut trail = Vec::new();
        // Some runs begin where the rare ways begin, and go on at random:
        // the install system up and read, then "Erase iPadOS" approved
        // there, or Install pressed while its files still download.
        let mut first: std::collections::VecDeque<u64> = match seed % 5 {
            0 => vec![100, 19, 22, 11, 12, 13],
            1 => vec![100, 19, 22, 18, 4],
            _ => vec![],
        }
        .into();
        let mut files = 0;
        for _ in 0..300 {
            if !slow_files {
                for asset in assets::ALL {
                    flow.assets.set(asset, AssetState::Ready);
                }
            }
            let scripted = !first.is_empty();
            let device = if scripted { devices[0].clone() } else { rng.of(&devices) };
            let event = match first.pop_front().unwrap_or_else(|| rng.next() % 36) {
                100 => seen(device.clone(), UsbMode::Install),
                // Slow files come one by one.
                32 | 35 if slow_files => {
                    files += 1;
                    Event::AssetReady([Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::KernelPackage][files % 4])
                }
                0..=2 => seen(device.clone(), rng.of(&modes)),
                3 => Event::Detached { id: device.id.clone() },
                4..=7 => Event::Continue,
                8 => Event::Skip,
                9 => Event::ConfirmSkip,
                10 => Event::MakeRoom,
                11 => Event::AskWholeIpad(true),
                12 => Event::ApproveWholeIpad(true),
                13 => Event::UseWholeIpad,
                14 => Event::Approve(true),
                15 => Event::Cancel,
                16 => Event::Retry,
                17 => Event::Timeout,
                18 => Event::EditAccount(account()),
                // The worker reads the disk it is open on, under what it
                // holds; the reading is on its way.
                19..=21 => {
                    if let Some(id) = &open {
                        let (layout, as_whole) = reads(held.as_ref(), id, &truth[&id.0]);
                        on_their_way.push(if as_whole { Event::EnvReadWhole { device: id.clone(), layout } } else { Event::EnvRead { device: id.clone(), layout } });
                    }
                    continue;
                }
                // A reading arrives: the oldest, any, or one once more.
                22..=24 if !on_their_way.is_empty() => {
                    let at = if scripted { 0 } else { (rng.next() % on_their_way.len() as u64) as usize };
                    late += usize::from(at + 1 < on_their_way.len());
                    if rng.next() % 4 == 0 { on_their_way[at].clone() } else { on_their_way.remove(at) }
                }
                25 => Event::StorageOf { device: device.id.clone(), layout: Some(truth[&device.id.0].clone()) },
                26 => Event::IpadosRead { device: device.id.clone(), layout: rng.of(&[fresh(), split_before()]) },
                27 => Event::ChainFailed("no".into()),
                28 => Event::InstallFinished { ok: false },
                29 => Event::AccountNeeded,
                30 => Event::ChooseDevice(device.id.clone()),
                31 => Event::SetOptions(Options { helper: rng.of(&[None, Some(Helper::Dopamine)]), start: rng.of(&[None, Some(Start::Palera1n)]), ..Options::default() }),
                32 => Event::AssetReady(rng.of(&assets::ALL)),
                // The disk is another one now (written from elsewhere).
                33 if rng.next() % 3 == 0 => {
                    truth.insert(device.id.0.clone(), rng.of(&disks));
                    continue;
                }
                // Another unit's install system says something.
                34 => Event::EnvRead { device: DeviceId("0xFFFF".into()), layout: rng.of(&disks) },
                _ => Event::SplitFinished { ok: true },
            };
            trail.push(format!("{event:?}"));
            let said = |what: &str| format!("seed {seed}: {what}\n  after {}", trail[trail.len().saturating_sub(14)..].join("\n        "));
            // The model: what the person's events approve on this screen.
            let on = flow.state.device().map(|d| d.id.clone());
            match (&event, &flow.state) {
                (Event::Approve(approved), State::ConfirmErase { device, layout, .. }) => erase = approved.then(|| (device.id.clone(), layout.clone())),
                (Event::Cancel, State::ConfirmErase { .. }) => erase = None,
                (Event::ConfirmSkip, State::Found { device, confirm_skip: true, .. }) if flow.options.settles_storage => {
                    place = flow.storage.as_ref().filter(|s| s.goes_in(&flow.space)).and_then(Agreed::place).map(|agreed| (device.id.clone(), agreed));
                }
                (Event::UseWholeIpad, state) if flow.confirming_whole && flow.whole_approved => {
                    let named = match state {
                        State::ChooseSplit { layout, .. } => Some((Whole::by_size(layout), true)),
                        State::CreateAccount { env: Some(l), .. } | State::NotPrepared { env: Some(l), .. } => Agreed::whole(Some(l)).into_whole().map(|w| (w, true)),
                        // Agreed before the storage was read: it has to
                        // hold a reading first.
                        State::Found { .. } => Agreed::whole(flow.storage.as_ref()).into_whole().map(|w| (w, false)),
                        _ => None,
                    };
                    whole = on.clone().zip(named).map(|(id, (named, verified))| (id, named, verified));
                }
                _ => {}
            }
            let reading = match &event {
                Event::EnvRead { device, layout } | Event::EnvReadWhole { device, layout } => Some((device.clone(), layout.clone(), matches!(event, Event::EnvReadWhole { .. }))),
                _ => None,
            };
            if let Some((device, layout, false)) = &reading {
                // An agreed whole disk is verified by a plain reading of
                // this device that is what was named.
                if let Some((id, named, verified)) = whole.as_mut() {
                    if id == device && on.as_ref() == Some(device) && named.holds(layout) {
                        *verified = true;
                    }
                }
            }
            let before = flow.clone();
            let shown_before = super::env_shown(&flow.state).cloned();
            let was_failed = matches!(flow.state, State::InstallFailed { .. });
            let (next, effects) = step(App::Installer, flow, event.clone());
            flow = next;
            // A reading is its device's, and a whole one its approval's.
            if let Some((device, _, as_whole)) = &reading {
                let taken = flow != before;
                assert!(!taken || on.as_ref() == Some(device), "{}", said("a reading of another device was taken"));
                let approved = before.whole_ipad && before.approval.as_deref().is_some_and(|a| a.device == *device && a.whole.is_some());
                assert!(!taken || !as_whole || approved, "{}", said("a reading made as all room was taken with no approval of the whole disk"));
            }
            // A start from a choice voids what was approved before it.
            let left_failed = was_failed && !matches!(flow.state, State::InstallFailed { .. });
            let choosing = matches!(flow.state, State::Connect | State::Several { .. } | State::Found { .. } | State::Unsupported { .. } | State::ChooseSplit { .. } | State::Splitting { .. } | State::SplitDone { .. } | State::WaitingForIpados { .. })
                || matches!(flow.state, State::DfuAgain { why, .. } if !why.installs())
                || left_failed;
            if choosing {
                (erase, whole) = (None, None);
                if !matches!(flow.state, State::Found { confirm_skip: true, .. }) && matches!(flow.state, State::Connect | State::Several { .. } | State::Found { .. } | State::ChooseSplit { .. }) {
                    place = None;
                }
            }
            match &flow.state {
                State::Installing { .. } => pressed_on = pressed_on.or(shown_before.clone()),
                _ => pressed_on = None,
            }
            let now = flow.state.device().map(|d| d.id.clone());
            let handed = flow.approval.as_deref();
            // 1. Whatever the worker is handed is for the flow's device.
            if let Some(handed) = handed {
                assert_eq!(Some(&handed.device), now.as_ref(), "{}", said("an approval for another device"));
            }
            // 2. The whole disk: only as a person approved it for this
            //    device since the last choice, with exactly what was named,
            //    and (agreed unseen) after a reading that is what was named.
            if let Some(named) = handed.and_then(|a| a.whole.as_ref()) {
                match &whole {
                    Some((id, approved, verified)) => {
                        assert_eq!((Some(id), approved), (now.as_ref(), named), "{}", said("the whole disk, not as it was approved"));
                        assert!(*verified, "{}", said("the whole disk before a reading that is what was named"));
                    }
                    None => panic!("{}", said("the whole disk, and nobody approved it")),
                }
            }
            let installing = matches!(flow.state, State::Installing { .. } | State::InstallFailed { .. } | State::Starting { .. });
            assert!(installing || flow.whole_ipad == handed.is_some_and(|a| a.whole.is_some()), "{}", said("the whole-disk switch without its approval"));
            // The driver: the approval reaches the worker before the step's
            // effects. One whose whole disk came, went or changed makes it
            // read again; what it read before stays on its way.
            let whole_of = |a: Option<&Approval>| a.and_then(|a| a.whole.clone().map(|named| (a.device.clone(), named)));
            let reread = whole_of(held.as_ref()) != whole_of(handed);
            held = handed.cloned();
            if let (Event::Attached { device, mode: UsbMode::Install }, true) = (&event, on.as_ref().is_none_or(|id| *id == device.id)) {
                open = Some(device.id.clone());
            }
            if let (true, Some(id)) = (reread, &open) {
                let (layout, as_whole) = reads(held.as_ref(), id, &truth[&id.0]);
                on_their_way.push(if as_whole { Event::EnvReadWhole { device: id.clone(), layout } } else { Event::EnvRead { device: id.clone(), layout } });
            }
            // 3. Writes. The worker decides by its own state; whatever it
            //    then takes from the disk as it really is was approved by a
            //    person for this device, and an install approved on the
            //    disk as it is isn't refused.
            let writing = effects.iter().any(|e| matches!(e, Effect::PrepareInstall | Effect::StartInstall(_)));
            if writing {
                assert!(!only_room, "{}", said("a run that only makes room writes"));
                let id = now.clone().unwrap_or_else(|| panic!("{}", said("written on no device")));
                let shown = super::env_shown(&flow.state).cloned().or(shown_before).or(pressed_on.clone()).unwrap_or_else(|| panic!("{}", said("written on no layout")));
                waited += usize::from(slow_files && matches!(event, Event::AssetReady(_)));
                // (A plan found written on the device has no reading here.)
                if shown.total_gb > 0 {
                    let real = &truth[&id.0];
                    match writes_on(held.as_ref(), &id, real) {
                        Some((layout, true)) => {
                            erased_whole += 1;
                            assert!(whole.as_ref().is_some_and(|(d, named, verified)| *d == id && *verified && named.holds(real)), "{}", said(&format!("the own system and all of {real:?} goes, and nobody approved that")));
                            assert_eq!(layout, shown, "{}", said("written on another layout than shown"));
                        }
                        Some((layout, false)) => {
                            written += 1;
                            assert_eq!(layout, shown, "{}", said("written on another layout than shown"));
                            let gone = layout.erased();
                            let on_form = erase.as_ref().is_some_and(|(d, l)| *d == id && *l == layout);
                            let agreed = place.as_ref().is_some_and(|(d, a)| *d == id && a.holds(&layout));
                            assert!(gone.is_empty() || on_form || agreed, "{}", said(&format!("{gone:?} erased, and nobody approved that")));
                        }
                        // Refused: right where the screen shows another
                        // disk than there is now (a late or doubled
                        // reading, a disk changed meanwhile). Never where
                        // it shows the disk as the worker reads it.
                        None => {
                            refused += 1;
                            assert_ne!(reads(held.as_ref(), &id, real).0, shown, "{}", said(&format!("the worker refuses an install on the disk as it is: handed {held:?}")));
                        }
                    }
                }
            }
            // An agreed place is used once.
            if reading.as_ref().is_some_and(|(device, ..)| now.as_ref() == Some(device)) && flow != before && !matches!(flow.state, State::CreateAccount { erase_approved: true, .. }) {
                place = None;
            }
        }
    }
    // The sequences do get there, by every way.
    assert!(written > 300 && erased_whole > 20 && refused > 20 && waited > 20 && late > 300, "{written} written, {erased_whole} whole disks, {refused} refused, {waited} after waiting for files, {late} late readings");
}

// ---- A round that begins where only the buttons lead out ----

#[test]
fn a_round_from_the_install_system_is_the_buttons_run_on_the_command_line() {
    let app = App::Installer;
    let not_prepared = |options: Options| Flow { state: State::NotPrepared { device: ipad6(), env: Some(installed_layout()) }, at: Some((ipad6().id, UsbMode::Install)), options, ..Flow::new() };
    // The storage has no room: Resize leaves the install system for the
    // split. Nothing restarts it from there but its buttons: their steps,
    // and Start counts them down.
    let (flow, e) = step(app, not_prepared(terminal()), Event::Continue);
    assert!(e.iter().all(|e| matches!(e, Effect::Fetch(_))), "nothing is sent to the device: {e:?}");
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Split, seen: Some(UsbMode::Install), by_hand: true, awaits_start: false, recovery: None, .. }), "{:?}", flow.state);
    assert!(flow.hand_waits() && !flow.offers_skip_recovery(app));
    let (flow, _) = step(app, flow, Event::Continue);
    assert!(flow.hand.is_some_and(|hand| hand.running()));
    // DFU mode ends it as it ends any round.
    let (flow, _) = steps_in(app, flow, vec![Event::Detached { id: ipad6().id }, dfu(ipad6())]);
    assert!(matches!(flow.state, State::WaitingForIpados { .. }), "{:?}", flow.state);
    // A loader likewise; a failed install tried again from the install system too.
    for mode in [UsbMode::Pongo, UsbMode::M1n1, UsbMode::Install] {
        let failed = Flow { state: State::InstallFailed { device: ipad6() }, at: Some((ipad6().id, mode)), options: terminal(), ..Flow::new() };
        let (flow, _) = step(app, failed, Event::Retry);
        assert!(matches!(flow.state, State::DfuAgain { by_hand: true, .. }) && flow.hand_waits(), "{mode:?}: {:?}", flow.state);
    }
    // From iOS and from a running Linux the round is as it was: Start
    // sends it into recovery mode.
    for mode in [UsbMode::Normal, UsbMode::Installed] {
        let failed = Flow { state: State::InstallFailed { device: ipad6() }, at: Some((ipad6().id, mode)), options: Options { restart_linux: true, ..terminal() }, ..Flow::new() };
        let (flow, _) = step(app, failed, Event::Retry);
        assert!(matches!(flow.state, State::DfuAgain { by_hand: false, awaits_start: true, .. }), "{mode:?}: {:?}", flow.state);
    }
    // The window's round there says to restart it, as before.
    let (flow, _) = step(app, not_prepared(Options::default()), Event::Continue);
    assert!(matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Install), by_hand: false, awaits_start: false, .. }) && !flow.hand_waits());
}

// ---- The room a run made ----

#[test]
fn room_made_in_this_run_is_agreed_as_made() {
    use agreed::Agreed;
    let app = App::Installer;
    let settles = |flow: Flow| Flow { options: Options { settles_storage: true, ..flow.options.clone() }, ..flow };
    let resized = |flow: Flow| steps_in(app, flow, vec![Event::SetIpadosBytes(63_500_000_000), Event::Approve(true), Event::Continue, Event::SplitFinished { ok: true }]).0;
    let done = resized(settles(split_flow(fresh())));
    assert!(matches!(done.state, State::SplitDone { .. }));
    assert_eq!(done.agreed.as_ref().map(|a| (&a.device, &a.agreed)), Some((&ipad6().id, &Agreed::Made { ipados_gb: 64 })));
    // On to the install: the room as made is not asked again.
    let (flow, _) = steps_in(app, done.clone(), vec![Event::Continue, Event::Detached { id: ipad6().id }, dfu(ipad6())]);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }) && flow.agreed.is_some(), "{:?}", flow.state);
    let made = Layout { ipados_gb: 63, ..disk(64, vec![], None) };
    let (held, _) = step(app, flow.clone(), Event::EnvRead { device: ipad6().id, layout: made.clone() });
    assert!(held.agreed_holds && !held.storage_changed && held.agreed.is_none());
    assert!(matches!(held.state, State::CreateAccount { env: Some(_), erase_approved: false, .. }));
    assert!(held.write_waiting || held.approval.as_deref().and_then(|a| a.place.as_ref()) == Some(&made));
    // Another storage than was made (another size, something that would
    // go): said, asked, and nothing of it approved.
    for other in [disk(96, vec![], None), disk(64, vec![part("BOOT", 1), part("Debian", 63)], Some(1))] {
        let (asked, e) = step(app, flow.clone(), Event::EnvRead { device: ipad6().id, layout: other });
        assert!(!asked.agreed_holds && asked.storage_changed && asked.agreed.is_none(), "{:?}", asked.state);
        assert!(!matches!(asked.state, State::CreateAccount { erase_approved: true, .. }) && !e.contains(&Effect::StartInstall(account())));
    }
    // For another device never; gone with any way back.
    let (other, _) = step(app, flow.clone(), Event::EnvRead { device: ipad7().id, layout: made });
    assert!(other == flow);
    let (back, _) = steps_in(app, done.clone(), vec![Event::Detached { id: ipad6().id }, dfu(ipad6())]);
    assert!(matches!(back.state, State::CreateAccount { .. }) && back.agreed.is_some(), "DFU mode by hand goes on to the install");
    let (back, _) = steps_in(app, back, vec![Event::Timeout, Event::Retry]);
    assert!(matches!(back.state, State::Found { .. }) && back.agreed.is_none(), "start over: {:?}", back.state);
    let _ = done;
    // A storage that was so already is the room as made, too.
    let (same, _) = steps_in(app, settles(split_flow(split_before())), vec![Event::SetIpadosBytes(64 * GB), Event::Approve(true), Event::Continue, Event::Continue, Event::SplitUnchanged, Event::SplitFinished { ok: true }]);
    assert_eq!(same.agreed.as_ref().map(|a| &a.agreed), Some(&Agreed::Made { ipados_gb: 64 }));
    // A split this run didn't confirm (found running), a run that only
    // makes room, and the window agree on nothing.
    let (reopened, _) = steps_in(app, settles(Flow::new()), vec![Event::Started, Event::SplitRunning { device: ipad6(), omarchy_gb: 32 }, Event::SplitFinished { ok: true }]);
    assert!(matches!(reopened.state, State::SplitDone { .. }) && reopened.agreed.is_none());
    let room = Flow { options: Options { settles_storage: true, only_room: true, ..Options::default() }, ..split_flow(fresh()) };
    assert!(resized(room).agreed.is_none());
    assert!(resized(split_flow(fresh())).agreed.is_none());
}

// ---- A release is its choice's ----

#[test]
fn a_release_for_a_system_no_longer_chosen_is_dropped() {
    let app = App::Installer;
    let release = |name: &str, version: &str| ReleaseInfo { name: name.into(), version: version.into(), ..release_of(name) };
    let (omarchy, alpine) = (Chosen { id: "omarchy-a".into(), channel: Channel::Stable }, Chosen { id: "minimal-linux".into(), channel: Channel::Stable });
    let needs = |gb: u64| Space::of(Some(gb * GB - BOOT_BYTES), None);
    // The list is up with its first system; the highlight moves on while
    // that one's release is still being read.
    let (flow, _) = asking(vec![seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert_eq!(flow.system, Some(omarchy.clone()));
    let (flow, _) = step(app, flow, Event::SelectSystem(1));
    assert_eq!((flow.system.clone(), flow.release.clone()), (Some(alpine.clone()), None));
    let before = flow.clone();
    let (flow, e) = step(app, flow, Event::ReleaseOf { system: omarchy.clone(), space: needs(8), release: release("Omarchy A", "0.6.4") });
    assert!(e.is_empty() && flow == before, "neither its name nor the space it needs is the choice's");
    // Its own release is taken, with its space.
    let (flow, _) = step(app, flow, Event::ReleaseOf { system: alpine.clone(), space: needs(4), release: release("Minimal Alpine", "3.21") });
    assert_eq!((flow.release.as_ref().map(|r| r.version.as_str()), flow.space.minimum_gb()), (Some("3.21"), 4));
    // The first one's, arriving after it: dropped too.
    let before = flow.clone();
    let (flow, _) = step(app, flow, Event::ReleaseOf { system: omarchy.clone(), space: needs(8), release: release("Omarchy A", "0.6.4") });
    assert!(flow == before);
    // Another channel of the same system is another choice.
    let (flow, _) = steps_in(app, flow, vec![Event::SelectSystem(0), Event::SetChannel(Channel::Dev)]);
    let before = flow.clone();
    let (flow, _) = step(app, flow, Event::ReleaseOf { system: omarchy, space: needs(8), release: release("Omarchy A", "0.6.4") });
    assert!(flow == before && flow.release.is_none());
    // With no choice from a list (a release given by its index), the
    // runtime says it plainly, as before.
    let (flow, _) = steps_in(app, Flow::new(), vec![Event::Started, Event::Space(needs(8)), Event::Release(release("Omarchy A", "0.6.4"))]);
    assert!(flow.release.is_some() && flow.space.minimum_gb() == 8);
}

// ---- Touch ID's calibration ----

#[test]
fn the_flow_knows_whether_touch_ids_calibration_goes_with_the_own_system() {
    let found = |boards: Option<Vec<String>>, device: Device| steps_in(App::Installer, Flow { touch_id_boards: boards, ..Flow::new() }, vec![Event::Started, seen(device, UsbMode::Normal)]).0;
    let told = Some(vec!["j71b".to_owned(), "n71".to_owned()]);
    assert!(found(told.clone(), ipad6()).touch_id_calibrated());
    assert!(!found(told.clone(), xr()).touch_id_calibrated(), "no Touch ID to calibrate");
    assert!(!found(None, ipad6()).touch_id_calibrated(), "not told");
    // The board's, whatever the mode and the screen; nothing without a device.
    let (flow, _) = steps_in(App::Installer, found(told.clone(), ipad6()), vec![Event::Skip, Event::ConfirmSkip, dfu(ipad6())]);
    assert!(matches!(flow.state, State::CreateAccount { .. }) && flow.touch_id_calibrated());
    assert!(!Flow { touch_id_boards: told, ..Flow::new() }.touch_id_calibrated());
}

// ---- What a helper says is its device's ----

#[test]
fn what_another_units_helper_says_counts_for_nothing() {
    let app = App::Installer;
    let of = |device: &Device, event: Event| Event::Of(device.id.clone(), Box::new(event));
    let progress = SplitProgress { before_bytes: 128 * GB, target_bytes: 64 * GB, measured_bytes: 100 * GB, step_target_bytes: None, step_from_bytes: None, confirmed_at: None, started_at: None, step_started_at: None };
    let splitting = steps_in(app, split_flow(fresh()), vec![Event::SetIpadosBytes(64 * GB), Event::Approve(true), Event::Continue]).0;
    // A second unit's helper, still answering: its split's end, its
    // progress, its refusals and its connection are not this split's.
    for said in [Event::SplitFinished { ok: true }, Event::SplitFinished { ok: false }, Event::SplitProgress(progress), Event::SplitRefused("no".into()), Event::SplitUnchanged, Event::CompanionLost, Event::SplitCancelled, Event::IpadosReady { layout: split_before() }] {
        let (flow, e) = step(app, splitting.clone(), of(&ipad7(), said.clone()));
        assert!(e.is_empty() && flow == splitting, "{said:?}");
    }
    let lost = step(app, split_flow(fresh()), Event::CompanionLost).0;
    let (flow, _) = step(app, lost.clone(), of(&ipad7(), Event::CompanionBack));
    assert!(!flow.companion, "the split screen stays closed to Continue");
    let (flow, _) = step(app, lost, of(&ipad6(), Event::CompanionBack));
    assert!(flow.companion);
    // Its own helper's count as ever, each as the event itself does.
    for said in [Event::SplitFinished { ok: true }, Event::SplitProgress(progress), Event::SplitRefused("no".into()), Event::SplitUnchanged] {
        let named = step(app, splitting.clone(), of(&ipad6(), said.clone()));
        assert!(named == step(app, splitting.clone(), said.clone()), "{said:?}");
    }
    assert!(matches!(step(app, splitting, of(&ipad6(), Event::SplitFinished { ok: true })).0.state, State::SplitDone { .. }));
    // Before any device is known, what a helper says is taken (a split
    // found running names its device itself).
    let (flow, _) = steps_in(app, Flow::new(), vec![Event::Started, of(&ipad6(), Event::SplitRunning { device: ipad6(), omarchy_gb: 32 })]);
    assert!(matches!(flow.state, State::Splitting { reopened: true, .. }));
}

// ---- A layout read again after a reconnect ----

#[test]
fn a_layout_refreshed_on_the_split_screen_keeps_what_was_chosen_where_it_still_fits() {
    use agreed::SplitApproval;
    let app = App::Installer;
    let refreshed = |layout: Layout| Event::LayoutRefreshed { device: ipad6().id, layout };
    let chosen = |layout: Layout| steps_in(app, split_flow(layout), vec![Event::SetIpadosBytes(60 * GB), Event::Approve(true)]).0;
    // The connection came back, and iPadOS uses a little more than before:
    // the screen has the new figures, the size chosen and its approval stay.
    let more = Layout { ipados_used_gb: 43, ..fresh() };
    let (flow, e) = step(app, chosen(fresh()), refreshed(more.clone()));
    assert!(e.is_empty());
    assert!(matches!(&flow.state, State::ChooseSplit { layout, omarchy_gb: 68, approved: true, .. } if *layout == more), "{:?}", flow.state);
    assert_eq!(flow.split_bytes, Some(60 * GB));
    // Confirming goes through, for the layout as it is now.
    let (flow, e) = step(app, flow, Event::Continue);
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 60 * GB }]);
    assert_eq!(flow.split_approval.as_deref(), Some(&SplitApproval { device: ipad6().id, layout: Some(more.clone()) }));
    // The slider's whole GB likewise.
    let slider = steps_in(app, split_flow(fresh()), vec![Event::SetOmarchySize(40), Event::Approve(true)]).0;
    let (flow, e) = steps_in(app, slider, vec![refreshed(more.clone()), Event::Continue]);
    assert_eq!(e, vec![Effect::StartSplit { omarchy_gb: 40 }]);
    assert_eq!(flow.split_approval.as_deref().and_then(|a| a.layout.clone()), Some(more.clone()));
    // With partitions that go, the same ones: the confirmation stands for them.
    let confirming = steps_in(app, split_flow(split_before()), vec![Event::SetIpadosBytes(60 * GB), Event::Approve(true), Event::Continue]).0;
    assert!(confirming.confirming_split);
    let (flow, e) = steps_in(app, confirming, vec![refreshed(Layout { ipados_used_gb: 43, ..split_before() }), Event::Continue]);
    assert_eq!(e, vec![Effect::Resize { ipados_bytes: 60 * GB }], "{:?}", flow.state);
    // The size no longer fits (iPadOS grew past it): chosen anew.
    let (flow, e) = step(app, chosen(fresh()), refreshed(Layout { ipados_used_gb: 70, ..fresh() }));
    assert!(e.is_empty() && flow.split_bytes.is_none());
    assert!(matches!(flow.state, State::ChooseSplit { approved: false, .. }));
    // Other partitions, another size of iPadOS, a snapshot that came or
    // went: another storage, chosen and confirmed anew.
    let others = [
        Layout { ipados_gb: 96, outside: vec![part("Debian", 32)], ..fresh() },
        Layout { total_gb: 64, ipados_gb: 64, ..fresh() },
        Layout { snapshot: held_layout().snapshot, ..fresh() },
        Layout { exact: Some(Exact { total: 128 * GB, ipados: 100 * GB, used: 41 * GB, floor: 41 * GB }), ..fresh() },
    ];
    for other in others {
        let (flow, e) = step(app, chosen(fresh()), refreshed(other.clone()));
        assert!(e.is_empty() && flow.split_bytes.is_none() && flow.split_approval.is_none(), "{other:?}");
        assert!(matches!(&flow.state, State::ChooseSplit { layout, approved: false, .. } if *layout == other), "{:?}", flow.state);
    }
    let named = steps_in(app, split_flow(split_before()), vec![Event::SetIpadosBytes(60 * GB), Event::Approve(true), Event::Continue]).0;
    let (flow, e) = steps_in(app, named, vec![refreshed(Layout { outside: vec![part("BOOT", 1), part("Fedora", 63)], ..split_before() }), Event::Continue]);
    assert!(!e.iter().any(|e| matches!(e, Effect::Resize { .. } | Effect::StartSplit { .. })), "another partition than was confirmed: {e:?}");
    assert!(flow.confirming_split || matches!(flow.state, State::ChooseSplit { approved: false, .. }));
    // Another unit's, and one that comes while the snapshot goes or off
    // the split screen, change nothing of the choice.
    let before = chosen(fresh());
    let (flow, _) = step(app, before.clone(), Event::LayoutRefreshed { device: ipad7().id, layout: more.clone() });
    assert!(flow == before);
    let (found, _) = steps(app, vec![Event::Started, seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    let (flow, e) = step(app, found.clone(), refreshed(more));
    assert!(e.is_empty() && flow == found);
}

/// The resize side, over random sequences: sizes in bytes and in whole
/// GB, the snapshot marked or removed by hand, partitions that go, the
/// cancel, storages that change under the helper, connections that drop
/// and come back, two devices, and the companion's worker as a model with
/// its own state (the device it is connected to, the layout it holds, the
/// confirmation it was last handed, what it said that is still on its
/// way). Whatever that worker would do to a storage was confirmed by a
/// person on the layout it holds, for that device, at a size that fits;
/// and a confirm on the layout it holds isn't refused.
#[test]
fn nothing_is_resized_or_erased_by_a_split_that_was_not_confirmed() {
    use agreed::SplitApproval;
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn of<T: Clone>(&mut self, from: &[T]) -> T {
            from[(self.next() % from.len() as u64) as usize].clone()
        }
    }
    // The worker's rule, as runtime/companion.rs has it (`confirmed`).
    fn confirmed(handed: Option<&SplitApproval>, connected: Option<&DeviceId>, held: Option<&Layout>) -> bool {
        match (handed, connected) {
            (Some(handed), Some(device)) => handed.device == *device && held.is_none_or(|held| handed.layout.as_ref() == Some(held)),
            _ => false,
        }
    }
    let devices = [on(ipad6(), "16.5"), on(ipad7(), "16.5")];
    let storages = [
        fresh(),
        Layout { ipados_used_gb: 43, ..fresh() },
        Layout { ipados_used_gb: 90, ..fresh() },
        split_before(),
        Layout { ipados_used_gb: 44, ..split_before() },
        Layout { outside: vec![part("BOOT", 1), part("Fedora", 63)], ..split_before() },
        held_layout(),
        Layout { exact: Some(Exact { total: 128 * GB, ipados: 128 * GB, used: 41_300_000_000, floor: 41_300_000_000 }), ..fresh() },
    ];
    let sizes = [20 * GB, 30 * GB, 45 * GB, 60 * GB, 63_500_000_000, 64 * GB, 100 * GB, 120 * GB, 127 * GB];
    let (mut resized, mut with_parts, mut after_snapshot, mut refused, mut cancelled, mut in_gb, mut kept) = (0, 0, 0, 0, 0, 0, 0);
    for seed in 1..=500u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let options = Options { settles_storage: seed % 2 == 0, only_room: seed % 7 == 0, recommend_named: seed % 3 == 0, ..Options::default() };
        let only_room = options.only_room;
        let (mut flow, _) = steps_in(App::Installer, Flow { options, ..Flow::new() }, vec![Event::Started]);
        // The storages as they really are.
        let mut truth: std::collections::BTreeMap<String, Layout> = devices.iter().map(|d| (d.id.0.clone(), rng.of(&storages))).collect();
        // The companion's worker.
        let mut connected: Option<DeviceId> = None;
        let mut held: Option<Layout> = None;
        let mut handed: Option<SplitApproval> = None;
        let mut on_their_way: Vec<Event> = Vec::new();
        // What the person did on the split screen: the layout it showed
        // when they approved, that they confirmed the partitions that go,
        // and that they asked for the snapshot to go.
        let mut approved_on: Option<Layout> = None;
        let mut parts_confirmed = false;
        let mut snapshot_asked = false;
        let mut trail = Vec::new();
        // Most runs begin on the way to the split screen.
        // Some with a snapshot that holds the space, marked to go.
        let mut first: std::collections::VecDeque<u64> = match seed % 6 {
            5 => vec![],
            1 => {
                truth.insert(devices[0].id.0.clone(), held_layout());
                vec![100, 4, 101, 22, 200, 201, 15, 4, 22]
            }
            _ => vec![100, 4, 101, 22],
        }
        .into();
        for _ in 0..300 {
            for asset in assets::ALL {
                flow.assets.set(asset, AssetState::Ready);
            }
            let scripted = !first.is_empty();
            let device = if scripted { devices[0].clone() } else { rng.of(&devices) };
            let said = |connected: &Option<DeviceId>, event: Event| match connected {
                Some(id) => Event::Of(id.clone(), Box::new(event)),
                None => event,
            };
            let event = match first.pop_front().unwrap_or_else(|| rng.next() % 40) {
                100 => dfu(device.clone()),
                200 => Event::MarkSnapshot(true),
                201 => Event::SetIpadosBytes(30 * GB),
                // The helper of a device answers: the worker connects to it
                // if it is the run's (the driver's rule) and reads.
                101 | 0..=1 => {
                    if flow.state.device().is_none_or(|d| d.id == device.id) && matches!(flow.state, State::WaitingForIpados { .. } | State::HelperSteps { .. } | State::ChooseSplit { .. } | State::Found { .. }) {
                        connected = Some(device.id.clone());
                        held = Some(truth[&device.id.0].clone());
                        on_their_way.push(said(&connected, Event::IpadosRead { device: device.id.clone(), layout: truth[&device.id.0].clone() }));
                    }
                    continue;
                }
                // Its connection drops and comes back: it reads again.
                2 | 37 => {
                    if let Some(id) = connected.clone() {
                        held = Some(truth[&id.0].clone());
                        on_their_way.push(said(&connected, Event::CompanionLost));
                        on_their_way.push(said(&connected, Event::CompanionBack));
                        on_their_way.push(said(&connected, Event::LayoutRefreshed { device: id.clone(), layout: truth[&id.0].clone() }));
                    }
                    continue;
                }
                // The storage is another one now (apps installed, a
                // partition written from elsewhere).
                3 | 38 => {
                    match rng.next() % 3 {
                        0 => drop(truth.insert(device.id.0.clone(), rng.of(&storages))),
                        // (Or iPadOS only uses a little more.)
                        _ => {
                            let now = truth.get_mut(&device.id.0).expect("a storage");
                            if now.exact.is_none() && now.ipados_used_gb + 12 < now.ipados_gb {
                                now.ipados_used_gb += 1;
                            }
                        }
                    }
                    continue;
                }
                4..=9 => Event::Continue,
                10..=13 => Event::SetIpadosBytes(rng.of(&sizes)),
                14 => Event::SetOmarchySize((rng.next() % 110) as u32),
                15..=17 => Event::Approve(true),
                18 => Event::Approve(false),
                19 => Event::MarkSnapshot(rng.next() % 3 != 0),
                20 => Event::RemoveSnapshot,
                21 => Event::CancelSplit,
                // What the worker said arrives: the oldest, any, or once more.
                22..=27 if !on_their_way.is_empty() => {
                    let at = if scripted || rng.next() % 3 != 0 { 0 } else { (rng.next() % on_their_way.len() as u64) as usize };
                    if rng.next() % 8 == 0 { on_their_way[at].clone() } else { on_their_way.remove(at) }
                }
                28 => Event::Cancel,
                29 => Event::Retry,
                30 => seen(device.clone(), rng.of(&[UsbMode::Normal, UsbMode::Dfu, UsbMode::Recovery])),
                31 => Event::Detached { id: device.id.clone() },
                32 => Event::AskRemoveSnapshot(true),
                33 => Event::RestartSnapshot,
                34 => Event::ChainFailed("no".into()),
                // Another unit's helper says something.
                35 => Event::Of(DeviceId("0xFFFF".into()), Box::new(rng.of(&[Event::SplitFinished { ok: true }, Event::CompanionBack, Event::IpadosReady { layout: fresh() }, Event::SplitRefused("no".into())]))),
                36 => Event::SetOptions(Options { helper: rng.of(&[None, Some(Helper::Palera1n), Some(Helper::Dopamine)]), ..Options::default() }),
                _ => Event::Skip,
            };
            trail.push(format!("{event:?}"));
            let told = |what: &str| format!("seed {seed}: {what}\n  after {}", trail[trail.len().saturating_sub(14)..].join("\n        "));
            // The person's part, on the screen as it is before the step.
            let shown_before = match &flow.state {
                State::ChooseSplit { layout, .. } => Some(layout.clone()),
                _ => None,
            };
            match (&event, &flow.state) {
                (Event::Approve(true), State::ChooseSplit { layout, .. }) => approved_on = Some(layout.clone()),
                (Event::Continue, State::ChooseSplit { approved: true, .. }) if flow.confirming_split => parts_confirmed = true,
                (Event::Continue, State::ChooseSplit { approved: true, .. }) if flow.snapshot_marked => snapshot_asked = true,
                (Event::RemoveSnapshot | Event::RestartSnapshot, State::ChooseSplit { .. }) => snapshot_asked = true,
                _ => {}
            }
            let fresh_layout = match &event {
                Event::Of(_, inner) => match &**inner {
                    Event::IpadosRead { layout, .. } => Some(layout.clone()),
                    _ => None,
                },
                _ => None,
            };
            let was_refreshed = matches!(&event, Event::Of(_, inner) if matches!(**inner, Event::LayoutRefreshed { .. }));
            let before = flow.clone();
            let (next, effects) = step(App::Installer, flow, event.clone());
            flow = next;
            // What another unit's helper says changes nothing.
            if let Event::Of(id, _) = &event {
                assert!(flow == before || before.state.device().is_none_or(|d| d.id == *id), "{}", told("another unit's helper was heard"));
            }
            // A refreshed layout keeps an approval only for the same
            // partitions and the same sizes.
            if let (true, Some(was), State::ChooseSplit { layout, approved: true, .. }) = (was_refreshed, &shown_before, &flow.state) {
                kept += usize::from(was != layout);
                assert!(was.outside == layout.outside && was.total_gb == layout.total_gb && was.ipados_gb == layout.ipados_gb && was.snapshot == layout.snapshot, "{}", told("an approval kept for another storage"));
            }
            // The person's approval is of the screen it was given on: a
            // layout chosen anew takes it back.
            if !matches!(flow.state, State::ChooseSplit { approved: true, .. } | State::Splitting { .. }) && !flow.snapshot_busy() && flow.split_after_snapshot.is_none() {
                (approved_on, parts_confirmed) = (None, false);
            }
            if !matches!(flow.state, State::ChooseSplit { .. } | State::Splitting { .. } | State::DfuAgain { .. } | State::WaitingForIpados { .. }) {
                snapshot_asked = false;
            }
            // The driver: the confirmation reaches the worker before the effects.
            handed = flow.split_approval.as_deref().cloned();
            let run_s = flow.state.device().map(|d| d.id.clone());
            for effect in &effects {
                let changes = matches!(effect, Effect::StartSplit { .. } | Effect::Resize { .. } | Effect::RemoveSnapshot { .. } | Effect::RenameSnapshot { .. });
                if !changes {
                    if matches!(effect, Effect::CancelSplit) {
                        cancelled += 1;
                        on_their_way.push(said(&connected, Event::SplitCancelled));
                    }
                    if matches!(effect, Effect::RefreshLayout) {
                        if let Some(id) = connected.clone() {
                            held = Some(truth[&id.0].clone());
                            on_their_way.push(said(&connected, Event::IpadosRead { device: id.clone(), layout: truth[&id.0].clone() }));
                        }
                    }
                    continue;
                }
                let screen = fresh_layout.clone().or(shown_before.clone());
                if !confirmed(handed.as_ref(), connected.as_ref(), held.as_ref()) {
                    // Refused: right where the screen showed another layout
                    // than the worker holds (it read again meanwhile), or it
                    // isn't connected to the run's device. Never on the
                    // layout it holds.
                    refused += 1;
                    assert!(connected != run_s || held != screen, "{}", told(&format!("the worker refuses {effect:?} on the layout it holds: handed {handed:?}")));
                    on_their_way.push(said(&connected, Event::SplitRefused("not the one confirmed".into())));
                    if let Some(id) = connected.clone() {
                        held = Some(truth[&id.0].clone());
                        on_their_way.push(said(&connected, Event::IpadosRead { device: id.clone(), layout: truth[&id.0].clone() }));
                    }
                    continue;
                }
                // It goes: on the device it is connected to, with the layout it holds.
                let (id, layout) = (connected.clone().expect("connected"), held.clone().expect("a layout"));
                assert_eq!(Some(&id), run_s.as_ref(), "{}", told("a job for another device than the run's"));
                assert_eq!(Some(&layout), screen.as_ref(), "{}", told("a job on another layout than the screen showed"));
                let total = layout.bytes().total;
                match effect {
                    Effect::RemoveSnapshot { name } | Effect::RenameSnapshot { name } => {
                        assert_eq!(layout.snapshot.as_ref().map(|s| &s.name), Some(name), "{}", told("another snapshot than the layout has"));
                        assert!(snapshot_asked || flow.snapshot_approved, "{}", told("a snapshot goes, and nobody asked for that"));
                        // It is gone: the storage without it, read again.
                        let without = Layout { ipados_floor_gb: 0, ipados_used_gb: 1, snapshot: None, ..layout.clone() };
                        truth.insert(id.0.clone(), without.clone());
                        held = Some(without.clone());
                        on_their_way.push(said(&connected, Event::IpadosRead { device: id.clone(), layout: without }));
                    }
                    split => {
                        let ipados = match split {
                            Effect::Resize { ipados_bytes } => *ipados_bytes,
                            Effect::StartSplit { omarchy_gb } => {
                                in_gb += 1;
                                assert!(*omarchy_gb <= layout.max_omarchy_gb(), "{}", told("more than iPadOS can spare"));
                                total.saturating_sub(u64::from(*omarchy_gb) * GB)
                            }
                            _ => unreachable!(),
                        };
                        resized += 1;
                        // A size the storage can take.
                        if matches!(split, Effect::Resize { .. }) {
                            assert!(ipados >= layout.least_ipados(false) && ipados <= total, "{}", told(&format!("iPadOS can't be {ipados} bytes on {layout:?}")));
                            assert!(only_room || ipados + u64::from(flow.space.minimum_gb()) * GB <= total, "{}", told("no room left for the system"));
                        }
                        // Confirmed by a person on this storage: approved on
                        // a screen with these partitions and these sizes
                        // (what iPadOS uses may have moved since), and what
                        // goes after iPadOS confirmed.
                        let approved = approved_on.as_ref().unwrap_or_else(|| panic!("{}", told("a split nobody approved")));
                        assert!(approved.outside == layout.outside && approved.total_gb == layout.total_gb && approved.ipados_gb == layout.ipados_gb, "{}", told(&format!("approved on {approved:?}, done on {layout:?}")));
                        with_parts += usize::from(!layout.outside.is_empty());
                        assert!(layout.outside.is_empty() || parts_confirmed, "{}", told(&format!("{:?} goes, and nobody confirmed that", layout.outside)));
                        after_snapshot += usize::from(fresh_layout.is_some());
                        // Done: the storage as resized, and the worker says so.
                        let after = Layout { ipados_gb: (ipados / GB) as u32, exact: None, outside: vec![], ..layout.clone() };
                        truth.insert(id.0.clone(), after.clone());
                        held = Some(after);
                        on_their_way.push(said(&connected, Event::SplitFinished { ok: true }));
                    }
                }
            }
            // The worker's device left: it holds nothing.
            if matches!(flow.state, State::Connect | State::Several { .. }) {
                (connected, held) = (None, None);
                on_their_way.clear();
            }
        }
    }
    assert!(
        resized > 300 && in_gb > 20 && with_parts > 30 && after_snapshot > 10 && refused > 20 && cancelled > 30 && kept > 20,
        "{resized} resized ({in_gb} in whole GB, {with_parts} with partitions going, {after_snapshot} after their snapshot), {refused} refused, {cancelled} cancelled, {kept} approvals kept through a refresh"
    );
}

// ---- A device in iOS that doesn't answer ----

#[test]
fn a_silent_device_is_reconnected_once_each_time_it_is_given_up_on() {
    let app = App::Installer;
    let asks = || steps_in(app, Flow { options: Options { reconnects: true, ..Options::default() }, ..Flow::new() }, vec![Event::Started]).0;
    let at = |dropped: bool| Event::Silent(Some(SilentAt { port: "0x1100000".into(), product: Some("iPhone".into()), dropped }));
    let said = |flow: &Flow| flow.silent.as_ref().map(|s| (s.what, s.text()));
    // Locked when it was plugged in, and usbmuxd has it: asked to unlock.
    let (flow, e) = step(app, asks(), at(false));
    assert!(e.is_empty());
    assert_eq!(said(&flow), Some((Silent::Unlock, (Some("Unlock your iPhone and tap **Trust**.".into()), "Waiting for your iPhone".into()))));
    // usbmuxd gave up on it: reconnected by software first, nothing asked yet.
    let (flow, e) = step(app, flow, at(true));
    assert_eq!(e, vec![Effect::Reconnect { port: "0x1100000".into() }]);
    assert_eq!(said(&flow), Some((Silent::Reconnecting, (None, "Reconnecting your iPhone".into()))));
    // Once: seen again while that runs, nothing more goes out.
    let (flow, e) = steps_in(app, flow, vec![at(true), at(false), at(true)]);
    assert!(e.is_empty() && flow.silent.as_ref().is_some_and(|s| s.what == Silent::Reconnecting));
    // It is back: unlock it. The next time it is given up on is tried again.
    let (back, _) = step(app, flow.clone(), Event::ReconnectEnded { port: "0x1100000".into(), back: true });
    assert_eq!(said(&back).map(|s| s.0), Some(Silent::Unlock));
    let (again, e) = steps_in(app, back.clone(), vec![at(false), at(true)]);
    assert_eq!(e, vec![Effect::Reconnect { port: "0x1100000".into() }]);
    assert_eq!(said(&again).map(|s| s.0), Some(Silent::Reconnecting));
    // Not back: unlock and replug, and no second try while it stays so.
    let (lost, _) = step(app, flow, Event::ReconnectEnded { port: "0x1100000".into(), back: false });
    assert_eq!(said(&lost), Some((Silent::Replug, (Some("Unlock your iPhone, then unplug the cable at the iPhone and plug it back in.".into()), "Waiting for your iPhone".into()))));
    let (lost, e) = steps_in(app, lost, vec![at(true), at(true)]);
    assert!(e.is_empty() && said(&lost).map(|s| s.0) == Some(Silent::Replug));
    // Replugged, usbmuxd has it again: unlock; given up on later: tried anew.
    let (lost, e) = steps_in(app, lost, vec![at(false), at(true)]);
    assert_eq!((e, said(&lost).map(|s| s.0)), (vec![Effect::Reconnect { port: "0x1100000".into() }], Some(Silent::Reconnecting)));
    // It answers, or left: nothing is said of it any more, and a late end
    // of a reconnect says nothing.
    let (gone, _) = steps_in(app, back, vec![Event::Silent(None), Event::ReconnectEnded { port: "0x1100000".into(), back: false }]);
    assert!(gone.silent.is_none());
    // Another port's end is not this one's; another device at another port starts anew.
    let (other, e) = steps_in(app, again, vec![Event::ReconnectEnded { port: "0x2".into(), back: false }]);
    assert!(e.is_empty() && said(&other).map(|s| s.0) == Some(Silent::Reconnecting));
    let (other, e) = step(app, other, Event::Silent(Some(SilentAt { port: "0x2".into(), product: None, dropped: true })));
    assert_eq!(e, vec![Effect::Reconnect { port: "0x2".into() }]);
    assert_eq!(other.silent.as_ref().map(|s| s.word()), Some("iPad"));
    // Never while the flow works on a device, nor while another orchard holds it.
    let (found, e) = steps_in(app, asks(), vec![seen(on(ipad6(), "16.5"), UsbMode::Normal), at(true)]);
    assert!(e.iter().all(|e| matches!(e, Effect::Fetch(_))) && found.silent.is_none());
    let (held, e) = steps_in(app, asks(), vec![Event::LockRefused(Some("held".into())), at(true)]);
    assert!(e.is_empty() && held.silent.is_none());
    let (found, _) = steps_in(app, asks(), vec![at(false), seen(on(ipad6(), "16.5"), UsbMode::Normal)]);
    assert!(found.silent.is_none(), "it answered");
    // A program that doesn't ask for it (the window): nothing of it.
    let (window, e) = steps(app, vec![Event::Started, at(true), Event::ReconnectEnded { port: "0x1100000".into(), back: false }]);
    assert!(e.iter().all(|e| matches!(e, Effect::Fetch(_))) && window.silent.is_none(), "{e:?}");
    let (kept, _) = step(app, asks(), Event::SetOptions(Options::default()));
    assert!(kept.options.reconnects, "the program's, whatever the Options say");
}

/// A thread with words of its own keeps them: another thread's flow doesn't
/// change them, and its own flow doesn't change another's.
#[test]
fn a_threads_own_device_words_stay_its_own() {
    crate::set_device_model_here(Model::IpadHome);
    std::thread::spawn(|| crate::set_device_model(Model::FireTvStick)).join().unwrap();
    assert_eq!(crate::device_word(), "iPad");
    crate::set_device_model(Model::Ipod);
    assert_eq!(crate::device_word(), "iPod touch");
    std::thread::spawn(|| assert_ne!(crate::device_word(), "iPod touch")).join().unwrap();
}
