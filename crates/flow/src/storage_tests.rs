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
    assert_eq!(flow.ctx().disk, true);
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
    let (flow, e) = steps(flow, vec![Event::Attached { device: phone32(), mode: UsbMode::Install }, Event::EnvRead { device: id, layout: empty }]);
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
    let (flow, _) = steps(flow, vec![Event::EnvRead { device: phone32().id, layout: empty }]);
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
