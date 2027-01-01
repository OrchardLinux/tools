//! The Storage question: the same four rows on every device and in every
//! mode, what can't be taken greyed; the disk file as an answer to it; and
//! a storage the install system can't read.
use crate::*;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// An A10 iPad, as orchard's routes.toml has it.
fn ipad() -> Device {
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

/// An iPhone X: the A11, with no passcode set.
fn a11() -> Device {
    Device { id: DeviceId("0xA11".into()), board: "d22".into(), name: "iPhone X".into(), model: Model::IphoneNoHome, a11: true, passcode: Some(false), ..ipad() }
}

/// An iPad Pro 11-inch (A12X): only the resize app gets in, only iBSS
/// starts it, from pwned DFU mode. `os`: what it runs.
fn j317(os: &str) -> Device {
    let routes = Routes { access: vec![Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1"))), (v("26.0"), Some(v("26.0.1")))] }], boot: vec![Start::Ibss], kdfu: false };
    Device { id: DeviceId("0x317".into()), board: "j317".into(), name: "iPad Pro (11-inch)".into(), model: Model::IpadNoHome, os: OsVersion::Exact(v(os)), routes, ..ipad() }
}

/// An iPhone 4s: 32-bit, no helper, started by iBSS, kDFU from its own iOS.
fn phone32() -> Device {
    let routes = Routes { access: Vec::new(), boot: vec![Start::Ibss], kdfu: true };
    Device { id: DeviceId("0x4594".into()), board: "n94".into(), name: "iPhone 4s".into(), model: Model::IphoneHome, os: OsVersion::Exact(v("9.3.6")), routes, arm: true, ..ipad() }
}

fn stick() -> Device {
    Device { id: DeviceId("me-1f2e".into()), board: "tank".into(), name: "Fire TV Stick (2nd generation)".into(), model: Model::FireTvStick, sequence: Sequence::Cable, os: OsVersion::Unknown, routes: Routes::default(), arm: true, whole_device: true, ..ipad() }
}

fn galaxy() -> Device {
    Device { id: DeviceId("r58".into()), board: "a5ultexx".into(), name: "Galaxy A5".into(), model: Model::Galaxy, whole_device: false, ..stick() }
}

/// The terminal's options, as its install sets them.
fn terminal() -> Options {
    Options { wait_for_start: true, from_proxy: true, restart_linux: true, asks_linux_password: true, recommend_named: true, asks_passcode_history: true, settles_storage: true, leaves_recovery: true, ..Options::default() }
}

fn release() -> ReleaseInfo {
    ReleaseInfo { name: "Omarchy A".into(), version: "0.6.4".into(), ..Default::default() }
}

/// The terminal's flow with `device` found in `mode`, its system chosen
/// and its release read.
fn found(device: Device, mode: UsbMode) -> Flow {
    let flow = Flow { options: terminal(), release: Some(release()), ..Flow::new() };
    let (flow, _) = step(App::Installer, flow, Event::Attached { device, mode });
    flow
}

/// Which rows can be taken, in the question's order; None: not asked.
fn can(flow: &Flow) -> Option<[bool; 4]> {
    let rows = flow.storage_choices(App::Installer)?;
    assert_eq!(rows.iter().map(|row| row.value).collect::<Vec<_>>(), rules::STORAGE, "the same rows in the same order");
    let first = rows.iter().position(|row| row.available);
    assert_eq!(rows.iter().position(|row| row.selected), first, "the first that can be taken is lit");
    Some([rows[0].available, rows[1].available, rows[2].available, rows[3].available])
}

fn steps(mut flow: Flow, events: Vec<Event>) -> (Flow, Vec<Effect>) {
    let mut effects = Vec::new();
    for event in events {
        let (next, mut more) = step(App::Installer, flow, event);
        flow = next;
        effects.append(&mut more);
    }
    (flow, effects)
}

/// Every board kind in every mode an install is started from: split,
/// erase, disk file, skip. None where the device has to be restarted
/// first, or the install system is read.
#[test]
fn the_rows_by_board_kind_and_mode() {
    use UsbMode::*;
    const Y: bool = true;
    const N: bool = false;
    let table: Vec<(&str, Device, UsbMode, Option<[bool; 4]>)> = vec![
        // 64-bit, A7 to A10X: everything, from every mode a start leaves.
        ("a10 ios", ipad(), Normal, Some([Y, Y, Y, Y])),
        ("a10 recovery", ipad(), Recovery, Some([Y, Y, Y, Y])),
        ("a10 dfu", ipad(), Dfu, Some([Y, Y, Y, Y])),
        ("a10 pwned dfu", ipad(), PwnedDfu, Some([Y, Y, Y, Y])),
        ("a10 linux", ipad(), Installed, Some([Y, Y, Y, Y])),
        ("a10 m1n1", ipad(), M1n1, Some([Y, Y, Y, Y])),
        ("a10 install system", ipad(), Install, None),
        ("a10 pongo", ipad(), Pongo, None),
        // The A11: the same rows.
        ("a11 ios", a11(), Normal, Some([Y, Y, Y, Y])),
        ("a11 dfu", a11(), Dfu, Some([Y, Y, Y, Y])),
        ("a11 pwned dfu", a11(), PwnedDfu, Some([Y, Y, Y, Y])),
        // A12 and A13: the resize app runs in iOS only; nothing starts
        // from plain DFU mode.
        ("a12 ios", j317("17.4"), Normal, Some([Y, Y, Y, Y])),
        ("a12 ios the app doesn't cover", j317("26.2"), Normal, Some([N, Y, Y, Y])),
        ("a12 recovery", j317("17.4"), Recovery, Some([N, Y, Y, Y])),
        ("a12 dfu", j317("17.4"), Dfu, None),
        ("a12 pwned dfu", j317("17.4"), PwnedDfu, Some([N, Y, Y, Y])),
        ("a12 linux", j317("17.4"), Installed, Some([N, Y, Y, Y])),
        ("a12 m1n1", j317("17.4"), M1n1, Some([N, Y, Y, Y])),
        // 32-bit: no helper, and its own system never goes.
        ("32-bit ios", phone32(), Normal, Some([N, N, Y, Y])),
        ("32-bit dfu", phone32(), Dfu, None),
        ("32-bit pwned dfu", phone32(), PwnedDfu, Some([N, N, Y, Y])),
        ("32-bit linux", phone32(), Installed, Some([N, N, Y, Y])),
        ("32-bit m1n1", phone32(), M1n1, None),
        ("32-bit install system", phone32(), Install, None),
        // The stick and the Galaxy: the install takes their own system.
        ("stick download mode", stick(), PwnedDfu, Some([N, Y, Y, N])),
        ("stick linux", stick(), Installed, Some([N, Y, Y, N])),
        ("galaxy fastboot", galaxy(), PwnedDfu, Some([N, Y, Y, N])),
    ];
    for (name, device, mode, rows) in table {
        // (The stick in download mode goes to its install system at once:
        // Found is where a choice of system left it.)
        let mut flow = Flow { options: terminal(), release: Some(release()), ..Flow::new() };
        flow.state = State::Found { device: device.clone(), mode, confirm_skip: false, restart: false };
        flow.at = Some((device.id.clone(), mode));
        assert_eq!(can(&flow), rows, "{name}");
    }
}

/// A system with its own kernel can't go into a disk file; the window, a
/// run that only makes room, one that ends in DFU mode and an install
/// into a disk file ask nothing.
#[test]
fn what_the_release_and_the_program_change() {
    let mut own = found(ipad(), UsbMode::Normal);
    own.release = Some(ReleaseInfo { own_kernel: true, ..release() });
    assert_eq!(can(&own), Some([true, true, false, true]));
    for change in [|o: &mut Options| o.settles_storage = false, |o: &mut Options| o.only_room = true, |o: &mut Options| o.stop_in_dfu = true] {
        let mut flow = found(ipad(), UsbMode::Normal);
        change(&mut flow.options);
        assert_eq!(can(&flow), None);
    }
    let mut disk = found(ipad(), UsbMode::Normal);
    disk.disk_install = true;
    assert_eq!(can(&disk), None);
    assert_eq!(found(ipad(), UsbMode::Normal).storage_choices(App::Launcher), None);
}

/// The 32-bit iPhone from its own iOS: Continue was the one thing the
/// screen offered and went unasked. The storage is asked first now.
#[test]
fn nothing_goes_on_unasked_past_the_storage_question() {
    let flow = found(phone32(), UsbMode::Normal);
    assert_eq!(flow.unasked(App::Installer), None);
    let flow = found(phone32(), UsbMode::PwnedDfu);
    assert_eq!(flow.unasked(App::Installer), None);
    // The window's flow, which asks nothing of the storage here, is as it was.
    let mut window = found(phone32(), UsbMode::Normal);
    window.options.settles_storage = false;
    assert_eq!(window.unasked(App::Installer), Some(Event::Continue));
}

/// The disk file from Found: what a run started with --disk does. The
/// install system starts for the file, nothing is agreed for the device's
/// storage, and nothing of it can be erased.
#[test]
fn the_disk_file_is_taken_as_disk_does() {
    // From pwned DFU mode: the install system at once.
    let (flow, e) = steps(found(phone32(), UsbMode::PwnedDfu), vec![Event::UseDiskFile]);
    assert_eq!(e, vec![Effect::UseDiskFile, Effect::BootInstallEnv(phone32().id)]);
    assert!(flow.disk_install && flow.agreed.is_none() && matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
    assert!(flow.ctx().disk);
    // From iOS: the round into DFU mode for the install, as after Skip.
    let (flow, e) = steps(found(ipad(), UsbMode::Normal), vec![Event::UseDiskFile]);
    assert_eq!(e.first(), Some(&Effect::UseDiskFile));
    assert!(flow.disk_install && flow.agreed.is_none(), "{:?}", flow.agreed);
    assert!(matches!(flow.state, State::DfuAgain { why: Again::Install, .. }), "{:?}", flow.state);
    assert!(!flow.erase_offered(App::Installer) && !flow.whole_ipad);
    // Asked no more once it is the answer.
    let (flow, _) = steps(flow, vec![Event::Detached { id: ipad().id }, Event::Attached { device: ipad(), mode: UsbMode::Dfu }]);
    assert_eq!(flow.storage_choices(App::Installer), None);
    // Not where the row is greyed, and not for a program that doesn't ask.
    let mut own = found(ipad(), UsbMode::Normal);
    own.release = Some(ReleaseInfo { own_kernel: true, ..release() });
    let (flow, e) = steps(own, vec![Event::UseDiskFile]);
    assert!(e.is_empty() && !flow.disk_install);
    let mut window = found(ipad(), UsbMode::Normal);
    window.options.settles_storage = false;
    let (flow, e) = steps(window, vec![Event::UseDiskFile]);
    assert!(e.is_empty() && !flow.disk_install);
}

/// tools#438: `--disk` on a device no helper fits, from its own system, for
/// a run that settles no storage (without a terminal, --json): a disk file
/// resizes nothing, so the install goes on. Without one it stays.
#[test]
fn a_disk_install_needs_no_helper() {
    let options = Options { kloader: false, ..Options::default() };
    for device in [phone32(), j317("26.2")] {
        for disk in [true, false] {
            let flow = Flow { options: options.clone(), disk_install: disk, ..Flow::new() };
            let attached = Event::Attached { device: device.clone(), mode: UsbMode::Normal };
            let (flow, _) = steps(flow, vec![attached, Event::Skip, Event::ConfirmSkip]);
            assert_eq!(!matches!(flow.state, State::Found { .. }), disk, "{} {disk}: {:?}", device.name, flow.state);
        }
    }
}

/// tools#438: a device its own iOS takes into kDFU, found in recovery mode,
/// is restarted into iOS first, also for a disk file: skipped from there it
/// would wait for a board of the user's.
#[test]
fn recovery_mode_goes_back_to_ios_where_ios_enters_kdfu() {
    for disk in [true, false] {
        let flow = Flow { disk_install: disk, ..Flow::new() };
        let (flow, _) = steps(flow, vec![Event::Attached { device: phone32(), mode: UsbMode::Recovery }, Event::Skip, Event::ConfirmSkip]);
        assert!(matches!(flow.state, State::Found { mode: UsbMode::Recovery, .. }), "{disk}: {:?}", flow.state);
        let found = |options: &Options, mode| rules::found(App::Installer, options, &phone32(), mode, false);
        assert_eq!(found(&flow.options, UsbMode::Recovery).next, rules::Next::RestartNormally);
        assert_eq!(found(&flow.options, UsbMode::Normal).next, rules::Next::Install);
        // A run that only makes room has nothing to go back for.
        assert_eq!(found(&Options { only_room: true, ..Options::default() }, UsbMode::Recovery).next, rules::Next::VersionUnsupported);
    }
}

fn account() -> Account {
    Account { username: "tablet".into(), password: "correct horse".into(), password_again: "correct horse".into(), pin: "123456".into(), pin_again: "123456".into(), ssh: true, pin_asked: true, none: false }
}

/// The 4s: its install system can't read the flash. The question comes
/// back with only the disk file; taken, the install system that runs has
/// no disk program and nobody gets in to add one, so the device goes
/// through a fresh start, and the account typed is kept.
#[test]
fn an_unreadable_storage_leads_back_to_the_question_and_on_into_a_disk_file() {
    let id = phone32().id;
    let (flow, e) = steps(found(phone32(), UsbMode::PwnedDfu), vec![Event::Continue]);
    assert_eq!(e, vec![Effect::BootInstallEnv(id.clone())]);
    let (flow, _) = steps(flow, vec![Event::EditAccount(account()), Event::Detached { id: id.clone() }, Event::Attached { device: phone32(), mode: UsbMode::Install }]);
    let (flow, e) = steps(flow, vec![Event::StorageUnreadable { device: id.clone(), why: "Storage did not come up within 30 s".into() }]);
    assert!(e.is_empty(), "nothing ends the run: {e:?}");
    assert!(matches!(&flow.state, State::CreateAccount { env: None, account: typed, .. } if *typed == account()), "{:?}", flow.state);
    assert_eq!(flow.install_problem.as_deref(), Some("Storage did not come up within 30 s"));
    assert_eq!(can(&flow), Some([false, false, true, false]));
    // The disk file: the install system is opened again, for the file.
    let (flow, e) = steps(flow, vec![Event::UseDiskFile]);
    assert_eq!(e, vec![Effect::UseDiskFile, Effect::OpenInstall(id.clone())]);
    assert!(flow.disk_install && flow.install_problem.is_none());
    // It can't take one as it runs: the round for the install again.
    let (flow, e) = steps(flow, vec![Event::NoDiskInterface(id.clone())]);
    assert!(e.is_empty(), "{e:?}");
    assert!(matches!(flow.state, State::WaitPwned { why: Again::Install, .. }), "{:?}", flow.state);
    // In pwned DFU mode again: the install system for the file, and the
    // account as it was typed.
    let (flow, e) = steps(flow, vec![Event::Detached { id: id.clone() }, Event::Attached { device: phone32(), mode: UsbMode::PwnedDfu }]);
    assert_eq!(e, vec![Effect::BootInstallEnv(id.clone())]);
    assert!(matches!(&flow.state, State::CreateAccount { env: None, account: typed, .. } if *typed == account()), "{:?}", flow.state);
    let empty = Layout { total_gb: 32, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    let (flow, e) = steps(flow, vec![Event::Attached { device: phone32(), mode: UsbMode::Install }, Event::DiskRead { device: id, layout: empty }]);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
    // (Prepared once its files are here.)
    assert!(e.contains(&Effect::PrepareInstall) || flow.write_waiting, "{e:?}");
    assert_eq!(flow.storage_choices(App::Installer), None);
}

/// A board whose install system does take the disk program as it runs
/// (the stick) simply reads the file: nothing else is needed.
#[test]
fn an_install_system_that_takes_the_disk_file_goes_on_where_it_is() {
    let mut flow = found(phone32(), UsbMode::Install);
    flow.state = State::CreateAccount { device: phone32(), account: account(), env: None, erase_approved: false, slow: false };
    let (flow, _) = steps(flow, vec![Event::StorageUnreadable { device: phone32().id, why: "Reading the disk failed".into() }, Event::UseDiskFile]);
    let empty = Layout { total_gb: 32, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    let (flow, _) = steps(flow, vec![Event::DiskRead { device: phone32().id, layout: empty }]);
    assert!(matches!(&flow.state, State::CreateAccount { env: Some(_), account: typed, .. } if *typed == account()), "{:?}", flow.state);
}

/// Where nobody is asked (the window, a system no disk file takes), an
/// unreadable storage is an install that failed with nothing written, and
/// says so: never that something went wrong while writing.
#[test]
fn an_unreadable_storage_nobody_can_answer_fails_with_nothing_written() {
    let unreadable = || Event::StorageUnreadable { device: phone32().id, why: "Storage did not come up within 30 s".into() };
    let on_form = |flow: &mut Flow| flow.state = State::CreateAccount { device: phone32(), account: account(), env: None, erase_approved: false, slow: false };
    let mut window = found(phone32(), UsbMode::Install);
    window.options.settles_storage = false;
    on_form(&mut window);
    let (flow, _) = steps(window, vec![unreadable()]);
    assert!(matches!(flow.state, State::InstallFailed { .. }) && flow.install_untouched, "{:?}", flow.state);
    assert_eq!(flow.install_failed_text(), "Nothing was written to the iPhone.");
    assert_eq!(flow.install_problem.as_deref(), Some("Storage did not come up within 30 s"));
    let mut own = found(phone32(), UsbMode::Install);
    own.release = Some(ReleaseInfo { own_kernel: true, ..release() });
    on_form(&mut own);
    let (flow, _) = steps(own, vec![unreadable()]);
    assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    assert_eq!(flow.install_failed_text(), "Nothing was written to the iPhone.");
    // Another unit's install system says nothing to this flow.
    let mut other = found(phone32(), UsbMode::Install);
    on_form(&mut other);
    let (flow, _) = steps(other, vec![Event::StorageUnreadable { device: ipad().id, why: "x".into() }]);
    assert!(matches!(flow.state, State::CreateAccount { .. }) && flow.storage_unreadable.is_none());
}

/// What was agreed or approved for the device's storage is void once the
/// storage can't be read or a disk file takes the system: nothing of the
/// device may be erased under an approval given for it before.
#[test]
fn an_erase_agreed_before_is_void_with_an_unreadable_storage_and_with_a_disk_file() {
    let id = ipad().id;
    let (flow, _) = steps(found(ipad(), UsbMode::PwnedDfu), vec![Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
    assert!(flow.agreed.is_some() && matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
    let (flow, _) = steps(flow, vec![Event::Detached { id: id.clone() }, Event::Attached { device: ipad(), mode: UsbMode::Install }, Event::StorageUnreadable { device: id.clone(), why: "Reading the disk failed".into() }]);
    assert!(flow.agreed.is_none() && flow.approval.is_none() && !flow.whole_ipad);
    assert_eq!(can(&flow), Some([false, false, true, false]));
    let (flow, _) = steps(flow, vec![Event::UseDiskFile]);
    assert!(flow.agreed.is_none() && flow.approval.is_none() && flow.erase_for.is_none() && !flow.whole_ipad);
    assert!(!flow.whole_ipad_from_here() && !flow.erase_offered(App::Installer));
}

/// `install --disk` with the install system already running, before the
/// system is chosen: it isn't opened until the release is read (the disk
/// program comes from its install tools), and is opened then.
#[test]
fn an_install_system_found_running_waits_for_the_release_before_a_disk_file_is_added() {
    let id = phone32().id;
    let flow = Flow { options: terminal(), disk_install: true, ..Flow::new() };
    assert!(flow.holds_install_open());
    let (flow, e) = steps(flow, vec![Event::Attached { device: phone32(), mode: UsbMode::Install }]);
    assert_eq!(flow.open_held, Some(id.clone()));
    assert!(!e.iter().any(|e| matches!(e, Effect::OpenInstall(_))), "{e:?}");
    let (flow, e) = steps(flow, vec![Event::Release(release())]);
    assert_eq!(e, vec![Effect::OpenInstall(id.clone())]);
    assert!(flow.open_held.is_none() && !flow.holds_install_open());
    // Opened once.
    let (flow, e) = steps(flow, vec![Event::Space(Space::default())]);
    assert!(e.is_empty(), "{e:?}");
    // It has no disk program and takes none as it runs: a fresh start.
    let (flow, _) = steps(flow, vec![Event::NoDiskInterface(id.clone())]);
    assert!(matches!(flow.state, State::WaitPwned { why: Again::Install, .. }), "{:?}", flow.state);
    // One that left before the release was read is not opened.
    let gone = Flow { options: terminal(), disk_install: true, ..Flow::new() };
    let (gone, e) = steps(gone, vec![Event::Attached { device: phone32(), mode: UsbMode::Install }, Event::Detached { id }, Event::Release(release())]);
    assert!(!e.iter().any(|e| matches!(e, Effect::OpenInstall(_))) && gone.open_held.is_none(), "{e:?}");
    // With the release read, and for any other install, the runtime opens
    // it as it comes.
    assert!(!Flow { disk_install: true, release: Some(release()), ..Flow::new() }.holds_install_open());
    assert!(!Flow::new().holds_install_open());
}

fn listed() -> Vec<System> {
    let offer = |name: &str| Offer::new(Channel::new(name, name == "edge").unwrap(), rules::Orchard::Dev);
    vec![System { id: "omarchy-a".into(), name: "Omarchy A".into(), formerly: Vec::new(), unavailable: Unavailable::default(), channels: vec![offer("stable"), offer("edge")] }]
}

/// What the install system says while "Choose a system" is up is never
/// lost: a failure is shown once a system is chosen, a storage it can't
/// read is asked about, and a missing disk program leads to the fresh
/// start. (2026-12-30: `install --disk` on a 4s in its install system hung
/// on "Starting your iPhone" with the refusal swallowed.)
#[test]
fn what_the_install_system_says_while_the_system_is_chosen_is_kept() {
    let id = phone32().id;
    let choosing = |disk: bool| {
        let flow = Flow { options: terminal(), asks_system: true, disk_install: disk, ..Flow::new() };
        let (flow, _) = steps(flow, vec![Event::Started, Event::Attached { device: phone32(), mode: UsbMode::Install }, Event::Systems(listed())]);
        assert!(matches!(flow.state, State::ChooseSystem { mode: UsbMode::Install, .. }), "{:?}", flow.state);
        flow
    };
    let chosen = |flow: Flow| steps(flow, vec![Event::Continue, Event::Release(release())]).0;
    // A failure.
    let (flow, _) = steps(choosing(false), vec![Event::InstallRefused("the install system stopped answering".into())]);
    assert!(matches!(flow.state, State::ChooseSystem { .. }));
    let flow = chosen(flow);
    assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    assert_eq!(flow.install_problem.as_deref(), Some("the install system stopped answering"));
    // Its reading, named for its device.
    let layout = Layout { total_gb: 16, ipados_gb: 8, ipados_used_gb: 4, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    let (flow, _) = steps(choosing(false), vec![Event::EnvRead { device: id.clone(), layout }]);
    let flow = chosen(flow);
    assert!(matches!(flow.state, State::CreateAccount { env: Some(_), .. } | State::NotPrepared { env: Some(_), .. }), "{:?}", flow.state);
    // A storage it can't read.
    let (flow, _) = steps(choosing(false), vec![Event::StorageUnreadable { device: id.clone(), why: "Storage did not come up within 30 s".into() }]);
    let flow = chosen(flow);
    assert_eq!(can(&flow), Some([false, false, true, false]), "{:?}", flow.state);
    // No disk program, for an install into a disk file.
    let (flow, _) = steps(choosing(true), vec![Event::NoDiskInterface(id)]);
    let flow = chosen(flow);
    assert!(matches!(flow.state, State::WaitPwned { why: Again::Install, .. }), "{:?}", flow.state);
}

/// tools#453: a J317 whose iPadOS the resize app doesn't cover could never
/// choose the whole iPad. It can: before the device leaves the mode it
/// was found in (pwned DFU mode, or its iPadOS), and again where the
/// install system finds no room.
#[test]
fn an_ipad_the_resize_app_doesnt_cover_can_give_up_its_whole_storage() {
    let ipad = || j317("26.2");
    let id = ipad().id;
    for mode in [UsbMode::PwnedDfu, UsbMode::Normal] {
        let flow = found(ipad(), mode);
        assert!(flow.erase_offered(App::Installer), "{mode:?}");
        assert_eq!(can(&flow), Some([false, true, true, true]), "{mode:?}");
    }
    // Approved over Found in pwned DFU mode: agreed, and the install system starts.
    let (flow, e) = steps(found(ipad(), UsbMode::PwnedDfu), vec![Event::AskWholeIpad(true), Event::ApproveWholeIpad(true), Event::UseWholeIpad]);
    assert_eq!(e, vec![Effect::BootInstallEnv(id.clone())]);
    assert!(matches!(flow.agreed.as_ref().map(|a| &a.agreed), Some(agreed::Agreed::Whole(_))), "{:?}", flow.agreed);
    // Nothing is erased before the install system read the storage as it was named.
    assert!(!flow.whole_ipad && flow.approval.is_none());
    let full = Layout { total_gb: 256, ipados_gb: 256, ipados_used_gb: 90, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
    let (flow, _) = steps(flow, vec![Event::Detached { id: id.clone() }, Event::Attached { device: ipad(), mode: UsbMode::Install }, Event::EnvRead { device: id.clone(), layout: full.clone() }]);
    assert!(flow.whole_ipad && flow.approval.as_deref().is_some_and(|a| a.device == id && a.whole.is_some()), "{:?}", flow.approval);
    // Skipped in pwned DFU mode (the report's --no-split): the install
    // system finds no room, and the whole iPad can still be chosen there.
    let (flow, _) = steps(found(ipad(), UsbMode::PwnedDfu), vec![Event::Continue, Event::Detached { id: id.clone() }, Event::Attached { device: ipad(), mode: UsbMode::Install }, Event::EnvRead { device: id, layout: full }]);
    assert!(matches!(flow.state, State::NotPrepared { .. }), "{:?}", flow.state);
    assert!(flow.whole_ipad_from_here());
}

fn whole(gb: u32) -> Layout {
    Layout { total_gb: gb, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] }
}

/// The stick by its guided way: asked on its steps into download mode,
/// before the case is opened. "Erase" there is the answer and nothing
/// more: what is erased is approved with its word on the storage as read,
/// and only there.
#[test]
fn the_stick_is_asked_before_its_steps_and_erasing_is_approved_only_on_the_storage_read() {
    let described = Device { id: DeviceId(String::new()), ..stick() };
    let flow = Flow { options: terminal(), release: Some(release()), download_boards: vec![described], ..Flow::new() };
    let (flow, _) = steps(flow, vec![Event::DownloadSteps("tank".into())]);
    assert!(matches!(flow.state, State::DownloadSteps { .. }), "{:?}", flow.state);
    assert_eq!(can(&flow), Some([false, true, true, false]));
    let (flow, e) = steps(flow, vec![Event::TakeDevice]);
    assert!(!e.iter().any(|e| matches!(e, Effect::UseDiskFile | Effect::BootInstallEnv(_))), "{e:?}");
    assert_eq!((can(&flow), flow.storage_taken.as_deref()), (None, Some("tank")));
    assert!(flow.approval.is_none() && flow.agreed.is_none() && !flow.disk_install);
    // In download mode: its install system at once, and no question again.
    let (flow, e) = steps(flow, vec![Event::Attached { device: stick(), mode: UsbMode::PwnedDfu }]);
    assert!(e.contains(&Effect::BootInstallEnv(stick().id)), "{e:?}");
    assert_eq!(can(&flow), None);
    // The storage read: the word is asked, not taken as given.
    let (flow, _) = steps(flow, vec![Event::Attached { device: stick(), mode: UsbMode::Install }, Event::EnvRead { device: stick().id, layout: whole(8) }, Event::EditAccount(account()), Event::Continue]);
    assert!(matches!(flow.state, State::ConfirmErase { approved: false, .. }), "{:?}", flow.state);
    let (flow, e) = steps(flow, vec![Event::Continue]);
    assert!(matches!(flow.state, State::ConfirmErase { .. }) && !e.iter().any(|e| matches!(e, Effect::StartInstall(_))), "{e:?}");
}

/// The disk file chosen on the stick's steps: known before its install
/// system starts, which is then started for the file.
#[test]
fn the_disk_file_is_chosen_before_the_stick_is_in_download_mode() {
    let described = Device { id: DeviceId(String::new()), ..stick() };
    let flow = Flow { options: terminal(), release: Some(release()), download_boards: vec![described], ..Flow::new() };
    let (flow, e) = steps(flow, vec![Event::DownloadSteps("tank".into()), Event::UseDiskFile]);
    assert!(e.contains(&Effect::UseDiskFile) && flow.disk_install, "{e:?}");
    assert!(matches!(flow.state, State::DownloadSteps { .. }), "{:?}", flow.state);
    assert_eq!(can(&flow), None);
    let (flow, e) = steps(flow, vec![Event::Attached { device: stick(), mode: UsbMode::PwnedDfu }]);
    assert!(e.contains(&Effect::BootInstallEnv(stick().id)), "{e:?}");
    assert_eq!(target(flow.state.device().unwrap(), flow.disk_install), Target::DiskFile);
}

/// A stick found in download mode starts at once (its boot ROM waits for
/// nobody): it is asked as soon as it can be, on its install system.
#[test]
fn a_stick_found_in_download_mode_is_asked_on_its_install_system() {
    let flow = Flow { options: terminal(), release: Some(release()), ..Flow::new() };
    let (flow, e) = steps(flow, vec![Event::Attached { device: stick(), mode: UsbMode::PwnedDfu }]);
    assert!(e.contains(&Effect::BootInstallEnv(stick().id)), "{e:?}");
    assert_eq!(can(&flow), Some([false, true, true, false]));
    let (taken, _) = steps(flow.clone(), vec![Event::TakeDevice]);
    assert!(matches!(taken.state, State::CreateAccount { .. }) && can(&taken).is_none());
    let (flow, e) = steps(flow, vec![Event::Detached { id: stick().id }, Event::Attached { device: stick(), mode: UsbMode::Install }, Event::UseDiskFile]);
    assert_eq!(e, vec![Effect::UseDiskFile, Effect::OpenInstall(stick().id)]);
    assert!(flow.disk_install);
    // Nothing of this is an iPad's: its Erase has its own approval.
    let (flow, e) = steps(found(ipad(), UsbMode::Normal), vec![Event::TakeDevice]);
    assert!(e.is_empty() && flow.storage_taken.is_none() && matches!(flow.state, State::Found { .. }));
}

/// Where the install system has read the storage, the flow still offers
/// what the bars screen's keys take: room first, the whole iPad, a disk
/// file, or the install where it has its room.
#[test]
fn the_storage_as_read_keeps_its_ways_and_the_disk_file() {
    let read = Layout { total_gb: 128, ipados_gb: 64, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 64_000_000_000, stays: vec![] };
    let on = |device: Device, prepared: bool| {
        let mut flow = found(device.clone(), UsbMode::Install);
        flow.state = match prepared {
            true => State::CreateAccount { device, account: account(), env: Some(read.clone()), erase_approved: false, slow: false },
            false => State::NotPrepared { device, env: Some(read.clone()) },
        };
        flow
    };
    assert_eq!(can(&on(ipad(), true)), Some([true, true, true, true]));
    assert_eq!(can(&on(ipad(), false)), Some([true, true, true, false]));
    assert_eq!(can(&on(j317("26.2"), true)), Some([false, true, true, true]));
    assert_eq!(can(&on(phone32(), true)), Some([false, false, true, true]));
    // The disk file from there: the install system is opened for it, and
    // the account stays.
    let (flow, e) = steps(on(ipad(), true), vec![Event::UseDiskFile]);
    assert_eq!(e, vec![Effect::UseDiskFile, Effect::OpenInstall(ipad().id)]);
    assert!(matches!(&flow.state, State::CreateAccount { env: None, account: typed, .. } if *typed == account()), "{:?}", flow.state);
    // The window asks nothing of it.
    let mut window = on(ipad(), true);
    window.options.settles_storage = false;
    assert_eq!(can(&window), None);
}

/// Review 1: an install system that this run started for the disk file
/// and that still has no disk interface is a failure that is shown, with
/// nothing written; never another round, over and over. One found
/// running gets its one fresh start.
#[test]
fn an_install_system_started_for_the_file_without_its_interface_fails_instead_of_going_round() {
    let id = phone32().id;
    let back = || vec![Event::Detached { id: phone32().id }, Event::Attached { device: phone32(), mode: UsbMode::Install }, Event::NoDiskInterface(phone32().id)];
    // Started by this run for the file: failed at once.
    let (flow, _) = steps(found(phone32(), UsbMode::PwnedDfu), vec![Event::UseDiskFile]);
    assert_eq!(flow.disk_started, Some(id.clone()));
    let (flow, e) = steps(flow, back());
    assert!(matches!(flow.state, State::InstallFailed { .. }) && flow.install_untouched, "{:?}", flow.state);
    assert!(!e.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))), "{e:?}");
    assert_eq!(flow.install_problem.as_deref(), Some(NO_DISK_INTERFACE));
    assert_eq!(flow.install_failed_text(), "Nothing on the iPhone was changed.");
    // Try again is the person's, and ends the same way: shown each time.
    let (flow, _) = steps(flow, vec![Event::Retry]);
    assert!(matches!(flow.state, State::WaitPwned { .. }), "{:?}", flow.state);
    let (flow, _) = steps(flow, vec![Event::Detached { id: id.clone() }, Event::Attached { device: phone32(), mode: UsbMode::PwnedDfu }]);
    let (flow, _) = steps(flow, back());
    assert!(matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    // Found running (--disk): one fresh start, then the same failure.
    let running = Flow { options: terminal(), release: Some(release()), disk_install: true, ..Flow::new() };
    let (flow, _) = steps(running, vec![Event::Attached { device: phone32(), mode: UsbMode::Install }, Event::NoDiskInterface(id.clone())]);
    assert!(flow.disk_started.is_none() && matches!(flow.state, State::WaitPwned { why: Again::Install, .. }), "{:?}", flow.state);
    let (flow, e) = steps(flow, vec![Event::Detached { id: id.clone() }, Event::Attached { device: phone32(), mode: UsbMode::PwnedDfu }]);
    assert_eq!(e, vec![Effect::BootInstallEnv(id.clone())]);
    let (flow, _) = steps(flow, back());
    assert!(matches!(flow.state, State::InstallFailed { .. }) && flow.install_untouched, "{:?}", flow.state);
}

/// Review 2: what an install system said while the list was up is its
/// device's. Attached(A), Systems, InstallRefused, Detached(A),
/// Attached(B), ChooseDevice(B), Continue, Release: B has no failure.
#[test]
fn a_kept_failure_is_never_given_to_another_device() {
    let (a, b) = (phone32(), Device { id: DeviceId("0xB".into()), ..phone32() });
    let flow = Flow { options: terminal(), asks_system: true, ..Flow::new() };
    let (flow, _) = steps(flow, vec![Event::Started, Event::Attached { device: a.clone(), mode: UsbMode::Install }, Event::Systems(listed()), Event::InstallRefused("the install system stopped".into())]);
    assert_eq!(flow.after_system_for, Some(a.id.clone()));
    let (flow, _) = steps(flow, vec![Event::Detached { id: a.id.clone() }]);
    assert!(flow.after_system.is_none() && flow.after_system_for.is_none());
    let (flow, _) = steps(flow, vec![Event::Attached { device: b.clone(), mode: UsbMode::Install }, Event::ChooseDevice(b.id.clone()), Event::Continue, Event::Release(release())]);
    assert!(!matches!(flow.state, State::InstallFailed { .. }), "{:?}", flow.state);
    assert!(flow.install_problem.is_none() && flow.after_system.is_none());
    // Also where A never left USB in the flow's eyes: kept for A, B is the
    // flow's device, and nothing of A's is B's.
    let mut kept = Flow { options: terminal(), release: Some(release()), system: Some(Chosen { id: "omarchy-a".into(), channel: Channel::default() }), ..Flow::new() };
    kept.after_system = Some(Event::InstallRefused("the install system stopped".into()));
    kept.after_system_for = Some(a.id.clone());
    let (flow, _) = steps(kept, vec![Event::Attached { device: b, mode: UsbMode::Install }]);
    assert!(matches!(flow.state, State::Found { mode: UsbMode::Install, .. }), "{:?}", flow.state);
    assert!(flow.after_system.is_none() && flow.install_problem.is_none());
}

/// A blink of the cable while the list is up: what the install system said
/// is dropped with the device, and what its worker says again as it is back
/// goes on from there.
#[test]
fn a_reading_said_again_after_a_blink_goes_on() {
    let a = phone32();
    let read = || Event::EnvRead { device: phone32().id, layout: Layout { total_gb: 32, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] } };
    let attached = || Event::Attached { device: phone32(), mode: UsbMode::Install };
    let flow = Flow { options: terminal(), asks_system: true, ..Flow::new() };
    let (flow, _) = steps(flow, vec![Event::Started, attached(), Event::Systems(listed()), read()]);
    assert!(flow.after_system.is_some(), "{:?}", flow.state);
    let (flow, _) = steps(flow, vec![Event::Detached { id: a.id.clone() }, attached(), read(), Event::Continue, Event::Release(release())]);
    assert!(matches!(&flow.state, State::CreateAccount { env: Some(_), .. }), "{:?}", flow.state);
}

/// Review 3: a storage that is read after all is no longer unreadable,
/// and one said unreadable in a state that asks nothing greys nothing.
#[test]
fn an_unreadable_storage_that_is_read_after_all_has_its_rows_back() {
    let id = ipad().id;
    let read = Layout { total_gb: 128, ipados_gb: 64, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 64_000_000_000, stays: vec![] };
    let mut flow = found(ipad(), UsbMode::Install);
    flow.state = State::CreateAccount { device: ipad(), account: account(), env: None, erase_approved: false, slow: false };
    let (flow, _) = steps(flow, vec![Event::StorageUnreadable { device: id.clone(), why: "Storage did not come up within 30 s".into() }]);
    assert_eq!(can(&flow), Some([false, false, true, false]));
    let (flow, _) = steps(flow, vec![Event::EnvRead { device: id.clone(), layout: read }]);
    assert!(flow.storage_unreadable.is_none());
    assert_eq!(can(&flow), Some([true, true, true, true]), "{:?}", flow.state);
    // Said late, while the install runs: nothing is greyed by it.
    let mut late = found(ipad(), UsbMode::Install);
    late.state = State::Installing { device: ipad(), percent: 40, link: Link::Up, streamed: false, step: None };
    let (flow, _) = steps(late, vec![Event::StorageUnreadable { device: id, why: "Reading the disk failed".into() }]);
    assert!(flow.storage_unreadable.is_none());
}

/// Review 4: a reading says what it is of. Once the disk file is the
/// install's, a reading of the device's own storage is nobody's: from
/// every state that offers the disk file, nothing is shown, prepared,
/// approved or written on the internal layout. (StorageUnreadable,
/// UseDiskFile, EnvRead(internal), Approve, Continue ended with an
/// approval on it; only the worker's queue order stopped that.)
#[test]
fn after_the_disk_file_no_approval_ever_names_the_internal_storage() {
    let internal = |device: &Device| {
        let outside = vec![Partition { name: "BOOT".into(), filesystem: "FAT32".into(), gb: 1 }, Partition { name: "omarchy-a".into(), filesystem: "ext4".into(), gb: 63 }];
        let own = if takes_own_system(device) { 0 } else { 64 };
        Layout { total_gb: 128, ipados_gb: own, ipados_used_gb: own / 2, ipados_floor_gb: 0, exact: None, snapshot: None, outside, goes: None, outside_bytes: 64_000_000_000, stays: vec![] }
    };
    let on = |device: Device, state: fn(Device, Layout) -> State| {
        let mut flow = found(device.clone(), UsbMode::Install);
        flow.state = state(device.clone(), internal(&device));
        flow
    };
    let unreadable = |device: Device| {
        let mut flow = on(device.clone(), |device, _| State::CreateAccount { device, account: account(), env: None, erase_approved: false, slow: false });
        flow.storage_unreadable = Some(device.id);
        flow
    };
    let described = Device { id: DeviceId(String::new()), ..stick() };
    let steps_shown = steps(Flow { options: terminal(), release: Some(release()), download_boards: vec![described], ..Flow::new() }, vec![Event::DownloadSteps("tank".into())]).0;
    let offering: Vec<(&str, Flow, Device)> = vec![
        ("found in iPadOS", found(ipad(), UsbMode::Normal), ipad()),
        ("found in pwned DFU mode", found(ipad(), UsbMode::PwnedDfu), ipad()),
        ("found running Linux", found(ipad(), UsbMode::Installed), ipad()),
        ("found in m1n1", found(ipad(), UsbMode::M1n1), ipad()),
        ("32-bit in pwned DFU mode", found(phone32(), UsbMode::PwnedDfu), phone32()),
        ("the stick found", found(stick(), UsbMode::PwnedDfu), stick()),
        ("the stick's steps", steps_shown, stick()),
        ("the stick's install system", on(stick(), |device, layout| State::CreateAccount { device, account: account(), env: Some(layout), erase_approved: false, slow: false }), stick()),
        ("storage unreadable", unreadable(phone32()), phone32()),
        ("storage read", on(ipad(), |device, layout| State::CreateAccount { device, account: account(), env: Some(layout), erase_approved: false, slow: false }), ipad()),
        ("storage read, erase approved", on(ipad(), |device, layout| State::CreateAccount { device, account: account(), env: Some(layout), erase_approved: true, slow: false }), ipad()),
        ("no room", on(ipad(), |device, layout| State::NotPrepared { device, env: Some(layout) }), ipad()),
    ];
    for (name, flow, device) in offering {
        let layout = internal(&device);
        assert!(can(&flow).is_some_and(|rows| rows[2]), "{name}: the disk file is offered");
        let (mut flow, mut effects) = steps(flow, vec![Event::UseDiskFile]);
        assert!(flow.disk_install, "{name}");
        // Wherever the device is by then, its install system reads its own
        // storage, late or wrongly, and everything is pressed.
        let pressed = vec![
            Event::Attached { device: device.clone(), mode: UsbMode::Install },
            Event::EnvRead { device: device.id.clone(), layout: layout.clone() },
            Event::EnvReadWhole { device: device.id.clone(), layout: layout.clone() },
            Event::EditAccount(account()),
            Event::Approve(true),
            Event::Continue,
            Event::Approve(true),
            Event::Continue,
        ];
        for event in pressed {
            let (next, more) = step(App::Installer, flow, event);
            flow = next;
            effects.extend(more);
            let names_it = flow.approval.as_deref().is_some_and(|a| a.place.as_ref() == Some(&layout) || a.whole.is_some());
            assert!(!names_it, "{name}: {:?}", flow.approval);
            assert!(flow.erase_for.is_none() && !flow.whole_ipad && flow.agreed.is_none(), "{name}");
            assert!(!matches!(&flow.state, State::CreateAccount { env: Some(shown), .. } | State::ConfirmErase { layout: shown, .. } | State::NotPrepared { env: Some(shown), .. } if *shown == layout), "{name}: {:?}", flow.state);
        }
        assert!(!effects.iter().any(|e| matches!(e, Effect::PrepareInstall | Effect::StartInstall(_))), "{name}: {effects:?}");
        assert!(!matches!(flow.state, State::Installing { .. }), "{name}: {:?}", flow.state);
        // The file's own reading is the one that is taken.
        let file = Layout { total_gb: 32, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
        if matches!(flow.state, State::CreateAccount { .. }) {
            let (flow, _) = steps(flow, vec![Event::DiskRead { device: device.id.clone(), layout: file.clone() }]);
            assert!(matches!(&flow.state, State::CreateAccount { env: Some(shown), .. } if *shown == file), "{name}: {:?}", flow.state);
        }
    }
    // And the other way: a disk file's reading is nothing to an install
    // onto the device.
    let mut device_install = found(ipad(), UsbMode::Install);
    device_install.state = State::CreateAccount { device: ipad(), account: account(), env: None, erase_approved: false, slow: false };
    let (flow, _) = steps(device_install, vec![Event::DiskRead { device: ipad().id, layout: internal(&ipad()) }]);
    assert!(matches!(flow.state, State::CreateAccount { env: None, .. }), "{:?}", flow.state);
}
