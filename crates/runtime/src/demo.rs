//! A scripted stand-in for the device and the work, to click through every
//! screen without hardware (`--demo`): no USB, no downloads, nothing on any
//! device. It answers the flow's effects with the events a real run would
//! send, after realistic pauses.
use crate::driver::Observer;
use orchard_flow::{step, Access, App, Device, DeviceId, Effect, Event, Flow, Helper, Layout, Model, OsVersion, Partition, Routes, Sequence, Start, Support, UsbMode, Version};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

/// The demo's device: the iPad 6, or ORCHARD_DEMO_DEVICE=appletv-hd or
/// appletv-4k, an Apple TV HD or 4K (1st generation), or n42 or n94, the
/// iPhone 5 or 4s (32-bit boards), with the same routes; or firetv, the Fire TV Stick
/// (2nd generation), which USB shows only in its boot ROM's download mode.
fn ipad() -> Device {
    if firetv() {
        return stick();
    }
    // ORCHARD_DEMO_SECOND: the other device was picked, and is the
    // scripted one from then on.
    if PHONE_PICKED.load(std::sync::atomic::Ordering::Relaxed) {
        return phone();
    }
    let device = ipad6();
    let (board, name, product, arm) = match std::env::var("ORCHARD_DEMO_DEVICE").ok().as_deref() {
        Some("appletv-hd") => ("j42d", "Apple TV HD", "AppleTV5,3", false),
        Some("appletv-4k") => ("j105a", "Apple TV 4K (1st generation)", "AppleTV6,2", false),
        Some("n42") => ("n42", "iPhone 5 (Global)", "iPhone5,2", true),
        Some("n94") => ("n94", "iPhone 4s", "iPhone4,1", true),
        _ => return device,
    };
    let (model, sequence) = crate::layout(product);
    // ORCHARD_DEMO_KDFU=1: the iPhone 5 starts from its own iOS, as the real
    // one does; =password: iOS wants its root password first.
    let mut device = device;
    if arm && std::env::var_os("ORCHARD_DEMO_KDFU").is_some() {
        device.routes = Routes { kdfu: true, from_dfu: from_dfu(), boot: vec![Start::Ibss], access: Vec::new() };
    }
    Device { board: board.into(), name: name.into(), model, sequence, arm, ..device }
}

/// ORCHARD_DEMO_FROM_DFU=1: the 32-bit phones start from DFU mode too.
fn from_dfu() -> bool {
    std::env::var_os("ORCHARD_DEMO_FROM_DFU").is_some()
}

/// The second device of ORCHARD_DEMO_SECOND was picked.
static PHONE_PICKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// ORCHARD_DEMO_SECOND=1: a second device on USB, an iPhone 4s running an
/// Omarchy A of ours. It says which one it is at once; the iPad, in
/// iPadOS, three seconds later, as usbmuxd and lockdown take.
fn phone() -> Device {
    Device {
        id: DeviceId("4594".into()),
        board: "n94".into(),
        name: "iPhone 4s".into(),
        model: Model::IphoneHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Unknown,
        routes: Routes { kdfu: true, from_dfu: from_dfu(), boot: vec![Start::Ibss], access: Vec::new() },
        arm: true,
        a11: false,
        passcode: None,
        whole_device: false,
    }
}

/// ORCHARD_DEMO_DEVICE=firetv: the Fire TV Stick.
fn firetv() -> bool {
    std::env::var("ORCHARD_DEMO_DEVICE").as_deref() == Ok("firetv")
}

/// The Fire TV Stick (2nd generation) in download mode, known by its
/// ME_ID's hash; Omarchy A takes its whole storage.
fn stick() -> Device {
    Device {
        id: DeviceId("5a1e".into()),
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

/// The boards USB shows only in download mode, as the data describes them
/// (Connect's link): the stick, not seen yet, in the demo that plays it
/// (`firetv`). Every other demo's Connect line is plain, as the approved
/// recordings have it: nothing of a stick is offered before its iPad
/// attaches.
fn download_boards(firetv: bool) -> Vec<Device> {
    match firetv {
        true => vec![Device { id: DeviceId(String::new()), ..stick() }],
        false => Vec::new(),
    }
}

/// A demo is on, before anything else runs: from here to the end of the
/// process nothing lists, opens, resets or switches a USB device, asks
/// usbmuxd, or reads from the network (`orchard_usb::guard`,
/// `orchard_cache::guard`; the two bottom crates share none, so each has
/// its switch and this sets both). Whatever asks all the same gets an
/// error that names what it asked for and from where. The demo's own
/// data and the files of this computer are read as ever.
pub fn seal() {
    orchard_usb::guard::seal_for_demo();
    orchard_cache::guard::seal_for_demo();
}

/// The demo's device.
pub fn device() -> Device {
    ipad()
}

/// The demo's iPad, whatever case is played: for tests that want a device
/// and run beside one that plays another (the cases are switches of the
/// whole process).
pub fn the_ipad() -> Device {
    ipad6()
}

/// Whether the demo's device is a 32-bit board (ORCHARD_DEMO_DEVICE=n42).
pub fn arm() -> bool {
    ipad().arm
}

/// orchard's list as the demo has it.
pub fn systems() -> Vec<crate::distributions::Distribution> {
    demo_systems()
}

fn ipad6() -> Device {
    Device {
        id: DeviceId("de30".into()),
        board: "j71b".into(),
        name: "iPad (6th generation)".into(),
        model: Model::IpadHome,
        sequence: Sequence::HomePower,
        support: Support::Supported,
        os: OsVersion::Unknown,
        // An A10, as routes.toml has it.
        arm: false,
        a11: false,
        passcode: None,
        whole_device: false,
        routes: Routes {
            access: vec![
                Access { named: false, helper: Helper::Palera1n, versions: vec![(Version(15, 0, 0), None)] },
                Access { named: false, helper: Helper::Amethyst, versions: vec![(Version(12, 0, 0), Some(Version(13, 7, 0)))] },
                Access { named: false, helper: Helper::Checkra1n, versions: vec![(Version(12, 0, 0), Some(Version(14, 8, 1)))] },
                Access { named: false, helper: Helper::Dopamine, versions: vec![(Version(15, 0, 0), Some(Version(18, 7, 1))), (Version(26, 0, 0), Some(Version(26, 0, 1)))] },
            ],
            boot: vec![Start::Ibss, Start::Palera1n, Start::Checkra1n],
            kdfu: false,
            from_dfu: false,
        },
    }
}

/// Why the start of `ORCHARD_DEMO_START=dfu` fails.
const FAILS_IN_DFU: &str = "the boot ROM did not run gaster's patch after the USB reset";

thread_local! {
    /// The demo's device has the ramdisk route too, as routes.toml has it
    /// (taken only by name): for a program that recommends it
    /// (`Options::recommend_named`), whose route question shows it. The
    /// run's own (its thread's): another run in the process has its own.
    static RAMDISK_ROUTE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The cases of the terminal's `install --demo`, by name: each is a set of
/// the script's switches (the `ORCHARD_DEMO_*` variables it reads), set
/// here before the driver starts, so that a frontend names the case and
/// nothing else. False for a name that is none.
/// - `fresh`: an iPad running iPadOS, room for the system on its storage;
/// - `existing`: it runs a Debian of ours, which lists its storage, wants
///   its user's password for the restart, and is replaced;
/// - `several`: two systems after iPadOS, of which one stays;
/// - `shrink`, `erase`: iPadOS has all of the storage;
/// - `retry`: the first start doesn't work (the device is back in its
///   own system);
/// - `missed`: the first try to enter DFU mode ends in iPadOS again,
///   whichever way was taken: the way is asked again;
/// - `retry-dfu`: it fails with the device still in DFU mode, where it
///   enumerates anew: asked, and nothing starts again by itself;
/// - `lost`: the start comes back only once the plug was put in again;
/// - `phone32`: an iPhone 5 on its own iOS, taken into kDFU from there;
/// - `unreadable`: an iPhone 4s in pwned DFU mode whose install system
///   can't read its storage; a disk file takes the system instead, after
///   a fresh start;
/// - `devices`: two devices on USB, an iPhone 4s running Omarchy A and
///   the iPad, which says which one it is three seconds after the phone;
/// - `firetv`: a Fire TV Stick in download mode;
/// - `no-account`, `usb-debugging`, `own-kernel`: the system sets no
///   account; lets this computer in by USB debugging; brings its own
///   kernel. `android`: all three, as an Android image has them.
pub fn play(case: &str) -> bool {
    // A demo is on: nothing real is touched from here.
    seal();
    let set = |name: &str, value: &str| std::env::set_var(name, value);
    match case {
        "fresh" | "several" | "shrink" | "erase" => {}
        "existing" => set("ORCHARD_DEMO_MODE", "linux"),
        "retry" => set("ORCHARD_DEMO_START", "fails"),
        "retry-dfu" => set("ORCHARD_DEMO_START", "dfu"),
        "missed" => set("ORCHARD_DEMO_FAILS", "1"),
        "lost" => set("ORCHARD_DEMO_LOST", "1"),
        "phone32" => {
            set("ORCHARD_DEMO_DEVICE", "n42");
            // =password stays: iOS wants its root password first.
            if std::env::var_os("ORCHARD_DEMO_KDFU").is_none() {
                set("ORCHARD_DEMO_KDFU", "1");
            }
        }
        "unreadable" => {
            set("ORCHARD_DEMO_DEVICE", "n94");
            set("ORCHARD_DEMO_KDFU", "1");
            set("ORCHARD_DEMO_MODE", "pwned");
            set("ORCHARD_DEMO_STORAGE", "unreadable");
        }
        "devices" => set("ORCHARD_DEMO_SECOND", "1"),
        "firetv" => set("ORCHARD_DEMO_DEVICE", "firetv"),
        "no-account" | "usb-debugging" | "own-kernel" => set("ORCHARD_DEMO_RELEASE", case),
        "android" => set("ORCHARD_DEMO_RELEASE", "no-account usb-debugging own-kernel"),
        _ => return false,
    }
    set(
        "ORCHARD_DEMO_ENV",
        match case {
            "existing" => "existing",
            "several" => "several",
            "shrink" | "erase" => "full",
            _ => "fresh",
        },
    );
    true
}

/// What the demo's release says of itself to a terminal: its version (the
/// one the approved screens show), the space it needs and recommends, and
/// that the installed system says when it is up.
pub const RELEASE_VERSION: &str = "0.6.4";
/// When the demo's device is on USB, in seconds from the start.
const FOUND_AFTER: f32 = 1.5;
/// How long the demo's executor takes to read a release for a program
/// that asks it itself ([`release`]): until the device is on USB.
pub const RELEASE_READ: Duration = Duration::from_millis(2000);
/// How long the terminal's demo reads orchard's list and a release:
/// longer than the half second after which a run says what it reads
/// ("Reading the list of systems", "Reading the release").
const READS: f32 = 0.8;
/// The release is read ahead, while the system and its version are
/// answered: it outlasts those answers by that half second.
const READS_RELEASE: f32 = 1.6;
/// A running Linux lists its storage from when it is found: until after
/// the release, and half a second more.
const READS_STORAGE: f32 = 3.2;
const NEEDS_GB: u64 = 8;
const RECOMMENDS_GB: u64 = 16;

/// The space the demo's system needs: 8 GB with its boot partition, 16 GB
/// recommended.
fn space() -> orchard_flow::Space {
    orchard_flow::Space::of(Some(NEEDS_GB * 1_000_000_000 - orchard_flow::BOOT_BYTES), Some(RECOMMENDS_GB * 1_000_000_000))
}

/// The demo's release as an executor hands it out (`Executor::release`),
/// for a program that reads the release itself (the command line's loop
/// for scripts): the same facts [`release_of`] gives the flow, the
/// system's name from the demo's list by the index the executor was set
/// to (`index`; the list's first where none was), the version, the user
/// `tablet`, a PIN, a "ready" file, and the space it needs and
/// recommends. Its files are named and never fetched: a demo downloads
/// nothing.
pub fn release(index: &str, arm: bool) -> orchard_boards::release::Release {
    use orchard_boards::release::{Access, Receipt, Release};
    let systems = demo_systems();
    let system = systems.iter().find(|d| !d.repository.is_empty() && index.contains(d.repository.as_str())).or(systems.first());
    let name = system.map_or_else(|| "Omarchy A".to_owned(), |d| d.system.name.clone());
    let says = declares;
    let file = |name: &str| Receipt { url: format!("demo:{name}"), bytes: 0, sha256: String::new(), expanded_bytes: None };
    Release {
        name,
        version: RELEASE_VERSION.to_owned(),
        account_user: Some("tablet".into()),
        account_pin: true,
        account: None,
        ready: Some("/run/demo-ready".into()),
        cmdline: None,
        base: if says("own-kernel") { "none" } else { "pacman" }.into(),
        no_account: says("no-account"),
        access: if says("usb-debugging") { Access::Adb } else { Access::Ssh },
        boards: Vec::new(),
        // As `space` has them for the flow.
        minimum_bytes: Some(NEEDS_GB * 1_000_000_000 - orchard_flow::BOOT_BYTES),
        recommended_bytes: Some(RECOMMENDS_GB * 1_000_000_000),
        root: file("root"),
        root_map: file("root-map"),
        pongo: None,
        m1n1: None,
        m1n1_armv7: Default::default(),
        install_tools: None,
        logo: None,
        board_data: None,
        platforms: Vec::new(),
        architecture: Some(if arm { "armv7" } else { "aarch64" }.into()),
    }
}

/// The device as it is seen in a mode: it tells its version only in its
/// own system (the iPad iPadOS 16.5, the iPhone 5 its iOS 10.3.4).
fn seen(mode: UsbMode) -> Device {
    let own = if arm() { Version(10, 3, 4) } else { Version(16, 5, 0) };
    let os = if mode == UsbMode::Normal { OsVersion::Exact(own) } else { OsVersion::Unknown };
    let mut device = Device { os, ..ipad() };
    if RAMDISK_ROUTE.with(|route| route.get()) && !device.routes.access.is_empty() {
        device.routes.access.insert(0, Access { named: true, helper: Helper::Ramdisk, versions: vec![(Version(12, 0, 0), None)] });
    }
    device
}

fn attached(mode: UsbMode) -> Event {
    Event::Attached { device: seen(mode), mode }
}

/// The split ran in this demo: it erased what was after iPadOS.
static SPLIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// An earlier system after iPadOS, which a split or an install erases.
fn earlier_system(gb: u32) -> Vec<Partition> {
    vec![
        Partition { name: "BOOT".into(), filesystem: "FAT32".into(), gb: 1 },
        Partition { name: "omarchy-a".into(), filesystem: "ext4".into(), gb: gb.saturating_sub(1) },
    ]
}

/// The size iPadOS was resized to in this demo, in bytes
/// ([`Effect::Resize`]); 0: not resized.
static RESIZED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What iPadOS reports before the split: 128 GB, 41 GB used.
/// ORCHARD_DEMO_EXISTING=1: an earlier system of 32 GB is there, so the
/// split asks before it erases it.
/// ORCHARD_DEMO_SMALL=1: a 16 GB iPad, too small for both systems.
/// ORCHARD_DEMO_SNAPSHOT=1: iPadOS 12's update snapshot holds the space
/// (an iPad Air on iPadOS 12.5.8: 32 GB, 13 GB used, APFS's minimum 32 GB),
/// until the demo removes it. `=running`: iPadOS runs from it until the demo
/// renames it (restart and remove). `=room`: 64 GB, 20 GB used, 19 GB held,
/// so the split has room with it too.
static SNAPSHOT_GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SNAPSHOT_RENAMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn ipados_layout() -> Layout {
    if let Some(kind) = std::env::var_os("ORCHARD_DEMO_SNAPSHOT") {
        let gone = SNAPSHOT_GONE.load(std::sync::atomic::Ordering::Relaxed);
        let renamed = SNAPSHOT_RENAMED.load(std::sync::atomic::Ordering::Relaxed);
        let running = kind == "running" && !renamed;
        let (total, used, held) = if kind == "room" { (64, 20, 19) } else { (32, 13, 19) };
        return Layout {
            total_gb: total,
            ipados_gb: total,
            ipados_used_gb: used,
            ipados_floor_gb: if gone { used } else { used + held },
            exact: None,
            snapshot: (!gone).then(|| orchard_flow::HeldSnapshot {
                name: if renamed { "orig-fs".into() } else { "com.apple.os.update-70289BA1F6D56969172F9644158091682F160483".into() },
                frees_gb: Some(held),
                removable: !running,
                runs_from: running,
                reason: None,
            }),
            outside: Vec::new(),
            goes: None, outside_bytes: 0,
            stays: vec![],
        };
    }
    // ORCHARD_DEMO_SMALL=1: the 16 GB iPad of the design (8.3, 8.20), 14 GB used.
    if std::env::var_os("ORCHARD_DEMO_SMALL").is_some() {
        return Layout { total_gb: 16, ipados_gb: 16, ipados_used_gb: 14, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] };
    }
    if std::env::var_os("ORCHARD_DEMO_EXISTING").is_some() && !SPLIT.load(std::sync::atomic::Ordering::Relaxed) {
        return Layout { total_gb: 128, ipados_gb: 96, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: earlier_system(32), goes: None, outside_bytes: 0, stays: vec![] };
    }
    Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }
}

/// ORCHARD_DEMO_ENV: the disk the install system finds. `fresh`: 32 GB free
/// (ORCHARD_DEMO_ROOM: how many); `existing`: a system to replace; `several`:
/// two, of which one stays; `full`: iPadOS has all of it.
fn env_disk(kind: &str) -> Option<Layout> {
    let room = std::env::var("ORCHARD_DEMO_ROOM").ok().and_then(|v| v.parse().ok()).unwrap_or(32u32);
    let part = |name: &str, gb: u32| Partition { name: name.into(), filesystem: "ext4".into(), gb };
    let boot = Partition { name: "BOOT".into(), filesystem: "FAT32".into(), gb: 1 };
    let (total, room) = if arm() || std::env::var_os("ORCHARD_DEMO_SMALL").is_some() { (16, room.min(10)) } else { (128, room) };
    let (room, outside, replaces) = match kind {
        "fresh" => (room, vec![], None),
        "existing" => (room, vec![boot, part("Debian", room.saturating_sub(1))], Some(1)),
        "several" => (room, vec![boot, part("Omarchy A", 11), part("Debian", room.saturating_sub(12))], Some(2)),
        "full" => (0, vec![], None),
        _ => return None,
    };
    let gb = |gb: u32| u64::from(gb) * 1_000_000_000;
    let goes = (room > 0).then(|| orchard_flow::Goes {
        bytes: replaces.map_or(gb(room) - orchard_flow::BOOT_BYTES, |i: usize| gb(outside[i].gb)),
        replaces,
        boot: (!outside.is_empty()).then_some(0),
    });
    Some(Layout { total_gb: total, ipados_gb: total - room, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside, goes, outside_bytes: gb(room), stays: vec![] })
}

/// The disk ORCHARD_DEMO_ENV names, as a running Linux lists it.
pub fn storage() -> Option<Layout> {
    env_disk(&std::env::var("ORCHARD_DEMO_ENV").ok()?)
}

/// What the install system reports: empty space after a split, which asked
/// about erasing by itself; the earlier system where the split was skipped,
/// so the install asks.
fn env_layout(omarchy_gb: u32) -> Layout {
    // The room a resize in bytes made in this demo is what the install
    // system finds, whatever the disk the demo began with.
    let resized = RESIZED.load(std::sync::atomic::Ordering::Relaxed);
    if resized > 0 {
        let total = u64::from(ipados_layout().total_gb) * 1_000_000_000;
        let room = total.saturating_sub(resized);
        let goes = (room > orchard_flow::BOOT_BYTES).then(|| orchard_flow::Goes { bytes: room - orchard_flow::BOOT_BYTES, replaces: None, boot: None });
        return Layout { total_gb: (total / 1_000_000_000) as u32, ipados_gb: (resized / 1_000_000_000) as u32, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes, outside_bytes: room, stays: vec![] };
    }
    if let Some(disk) = std::env::var("ORCHARD_DEMO_ENV").ok().as_deref().and_then(env_disk) {
        return disk;
    }
    let split = SPLIT.load(std::sync::atomic::Ordering::Relaxed);
    let bytes = u64::from(omarchy_gb) * 1_000_000_000;
    let goes = match split {
        true => orchard_flow::Goes { bytes: bytes.saturating_sub(orchard_flow::BOOT_BYTES), replaces: None, boot: None },
        // The earlier system goes; its boot partition is used on.
        false => orchard_flow::Goes { bytes: bytes.saturating_sub(1_000_000_000), replaces: Some(1), boot: Some(0) },
    };
    Layout {
        total_gb: 128,
        ipados_gb: 128 - omarchy_gb,
        ipados_used_gb: 41,
        ipados_floor_gb: 0,
        exact: None,
        snapshot: None,
        outside: if split { Vec::new() } else { earlier_system(omarchy_gb) },
        goes: Some(goes), outside_bytes: 0,
        stays: vec![],
    }
}

/// The disk once iPadOS is erased: all of it is room.
fn erased_layout() -> Layout {
    let total = ipados_layout().total_gb;
    let bytes = u64::from(total) * 1_000_000_000;
    let goes = orchard_flow::Goes { bytes: bytes - orchard_flow::BOOT_BYTES, replaces: None, boot: None };
    Layout { total_gb: total, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: Some(goes), outside_bytes: bytes, stays: vec![] }
}

/// orchard's list as the demo has it: Omarchy A and Minimal Alpine;
/// ORCHARD_DEMO_SYSTEMS=N: the first N of fifteen, to see the list scroll.
/// Fedora Remix has no 32-bit version, as orchard's list says.
/// orchard's list of systems as the demo has it, offline: a copy of
/// orchard's distributions.toml (its systems, their order, channels and
/// architectures; edge is Omarchy A's first channel, so the one it starts
/// with). Keep it in step with that file. ORCHARD_DEMO_SYSTEMS=N above its
/// length adds made-up systems after it, for a long list.
const DEMO_LIST: &str = r#"schema = 1

[[distribution]]
id = "omarchy-a"
name = "Omarchy A"
repository = "OrchardLinux/omarchy-a"
channels = [{ name = "edge", orchard = "dev" }, { name = "stable", orchard = "dev" }]

[[distribution]]
id = "alpine"
formerly = ["minimal-linux"]
name = "Minimal Alpine"
repository = "OrchardLinux/alpine"
channels = [{ name = "stable", orchard = "dev" }]

[[distribution]]
id = "debian"
name = "Debian"
repository = "OrchardLinux/debian"
channels = [{ name = "stable", orchard = "dev" }]

[[distribution]]
id = "archlinuxarm"
name = "Arch Linux ARM"
repository = "OrchardLinux/archlinuxarm"
channels = [{ name = "stable", orchard = "dev" }]

[[distribution]]
id = "fedora"
name = "Fedora Remix"
repository = "OrchardLinux/fedora"
channels = [{ name = "stable", orchard = "dev" }]
architectures = ["aarch64"]
unavailable = { armv7 = "Fedora has no 32-bit ARM version." }
"#;

fn demo_systems() -> Vec<crate::distributions::Distribution> {
    let mut list = crate::distributions::parse(DEMO_LIST).expect("the demo's copy of orchard's list parses");
    let wordmark = include_str!("../../../packaging/omarchy-a-wordmark.svg");
    list[0].wordmark = Some(wordmark.trim().to_owned());
    let made_up = [("postmarketos", "postmarketOS"), ("nixos", "NixOS"), ("ubuntu", "Ubuntu"), ("opensuse", "openSUSE"), ("void", "Void Linux"), ("gentoo", "Gentoo"), ("manjaro", "Manjaro")];
    let n: usize = std::env::var("ORCHARD_DEMO_SYSTEMS").ok().and_then(|v| v.parse().ok()).unwrap_or(list.len()).clamp(1, list.len() + made_up.len());
    for (id, name) in made_up.iter().take(n.saturating_sub(list.len())) {
        let mut extra = list[2].clone();
        extra.system.id = (*id).into();
        extra.system.name = (*name).into();
        extra.repository = format!("OrchardLinux/{id}");
        list.push(extra);
    }
    list.truncate(n);
    list
}

/// The release of the system in effect, as the demo has it: the system's
/// name from its list, the account the terminal's demo has asked for so far
/// (the user `tablet`, a lock screen PIN). For the window no version, which
/// only a published release has, and nothing says "ready"; a terminal
/// (`terminal`) gets both, as its demo had them from the published release.
fn release_of(flow: &Flow, systems: &[crate::distributions::Distribution], terminal: bool) -> Option<orchard_flow::ReleaseInfo> {
    let system = match &flow.system {
        Some(chosen) => systems.iter().map(|d| &d.system).find(|s| s.id == chosen.id),
        None => flow.systems.first(),
    }?;
    let version = if terminal { RELEASE_VERSION.to_owned() } else { String::new() };
    let says = declares;
    let own_kernel = says("own-kernel");
    Some(orchard_flow::ReleaseInfo {
        name: system.name.clone(),
        version,
        account_user: Some("tablet".into()),
        account_pin: true,
        ready: terminal && !own_kernel,
        no_account: says("no-account"),
        access: if says("usb-debugging") { orchard_flow::WayIn::Adb } else { orchard_flow::WayIn::Ssh },
        own_kernel,
        ..Default::default()
    })
}

/// ORCHARD_DEMO_RELEASE: whether the demo's release declares `what` ([`play`]).
fn declares(what: &str) -> bool {
    std::env::var("ORCHARD_DEMO_RELEASE").unwrap_or_default().split_whitespace().any(|word| word == what)
}

/// ORCHARD_DEMO_SPLIT=interrupted: whether this resize is the one a
/// restart interrupts (the first that shrinks, once in a run).
fn split_interrupts(before: u64, target: u64) -> bool {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    before > target && std::env::var("ORCHARD_DEMO_SPLIT").as_deref() == Ok("interrupted") && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// How far a resize from `before` to `target` had got when the device
/// restarted: a fifth of the way.
fn interrupted_at(before: u64, target: u64) -> u64 {
    before - before.saturating_sub(target) / 5
}

/// A resize that a restart interrupts, with the seconds after its start:
/// its first steps, the device off USB, back in its own system with no
/// helper, and what its copy of the split's record says then: running
/// when it was written, at the size approved, a fifth of the way there.
/// The flow asks to go on, takes the round into DFU mode for the helper,
/// and continues at that size (Effect::ContinueSplit).
fn interrupted(before: u64, target: u64, total: u64) -> Vec<(f32, Event)> {
    let at = interrupted_at(before, target);
    let mut script: Vec<(f32, Event)> = (0..=10u64)
        .map(|i| {
            let measured = before - (before - at) * i / 10;
            (0.1 * i as f32, Event::SplitProgress(orchard_flow::SplitProgress { before_bytes: before, target_bytes: target, measured_bytes: measured, step_target_bytes: None, step_from_bytes: None, confirmed_at: None, started_at: None, step_started_at: None }))
        })
        .collect();
    let record = orchard_flow::SplitRecord { running: true, interrupted: false, approved_apfs_bytes: target, splittable_bytes: total, apfs_bytes: at, step: Some((2, 10, before, at)), restarts: 0, route: None };
    script.push((1.5, Event::Detached { id: ipad().id }));
    script.push((5., attached(UsbMode::Normal)));
    script.push((5.5, Event::SplitChecked(orchard_flow::SplitCheck::Interrupted(record))));
    script
}

/// Where the demo's locked device is on USB.
const LOCKED_AT: &str = "demo";

/// The demo's device as a locked one says itself: by its kind alone.
fn locked_at(dropped: bool) -> orchard_flow::SilentAt {
    let product = if ipad().name.starts_with("iPhone") { "iPhone" } else { "iPad" };
    orchard_flow::SilentAt { port: LOCKED_AT.into(), product: Some(product.into()), dropped }
}

/// ORCHARD_DEMO_LOCKED: the device was locked when it was plugged in, and
/// what follows, each with the seconds after it is plugged in.
/// `1`: this computer's usbmuxd has it, and it is unlocked after 4 s.
/// `dropped`, `replug`: usbmuxd gave up on it, as on one locked for some
/// minutes; what comes then follows its reconnect ([`reconnected`]).
fn locked(how: &str) -> Vec<(f32, Event)> {
    match how {
        "dropped" | "replug" => vec![(0., Event::Silent(Some(locked_at(false)))), (2., Event::Silent(Some(locked_at(true))))],
        // (Unlocked, it answers: found, with nothing in between.)
        _ => vec![(0., Event::Silent(Some(locked_at(false)))), (4., attached(UsbMode::Normal))],
    }
}

/// What follows the reconnect by software of the locked device at `port`.
/// `dropped`: it is back in usbmuxd after 2 s, and unlocked 3 s later.
/// `replug`: it isn't back; the person unlocks and replugs it, and it
/// answers 6 s after.
fn reconnected(how: &str, port: &str) -> Vec<(f32, Event)> {
    let port = port.to_owned();
    match how {
        "replug" => vec![(2., Event::ReconnectEnded { port, back: false }), (8., attached(UsbMode::Normal))],
        _ => vec![(2., Event::ReconnectEnded { port, back: true }), (2.1, Event::Silent(Some(locked_at(false)))), (5., attached(UsbMode::Normal))],
    }
}

/// Whether the scripted person restarts a device found in `mode` at the
/// start of a round: where nothing of the program's leads out of it (the
/// install system, a loader). A running Linux only for a program that
/// leaves it running; one that restarts it itself (`restart_linux`,
/// `stop_in_dfu`) asks the person for Start, its password, or what to do
/// when it doesn't answer, and nothing happens behind those questions.
fn restarts_by_itself(mode: UsbMode, options: &orchard_flow::Options) -> bool {
    let program_restarts = mode == UsbMode::Installed && (options.restart_linux || options.stop_in_dfu);
    orchard_flow::rules::user_restarts(mode) && !program_restarts
}

/// Runs the flow against the script until the receiver closes.
/// `given`: the run's options; wait_for_start (the command line's) asks for Enter before each
/// restart into recovery mode, as its real runs do.
#[allow(clippy::too_many_arguments)]
pub fn run(app: App, one_app: bool, system: Option<String>, asks_system: bool, channel: Option<orchard_flow::Channel>, given: orchard_flow::Options, mut observer: impl Observer, input: Receiver<Event>, _events: Sender<Event>) {
    // Events due at a time, in order.
    let mut due: Vec<(Instant, Event)> = Vec::new();
    let at = |secs: f32| Instant::now() + Duration::from_secs_f32(secs);
    let systems = demo_systems();
    // A link's system or the terminal's, as the driver gives it; a program
    // that named one and doesn't ask has read the list before it started
    // (driver::start_named), so its flow has it at once.
    let listed = !one_app && !asks_system && system.is_some();
    // (The iPad 6 and the Apple TV 4K start their ramdisk through Pongo.)
    let through_pongo = Some(vec!["j71b".to_owned(), "j105a".to_owned()]);
    let mut flow = Flow { one_app, only_system: system, asks_system: asks_system && !one_app, channel, download_boards: download_boards(firetv()), ramdisk_through_pongo: through_pongo, touch_id_boards: Some(vec!["j71b".to_owned()]), ..Flow::new() };
    // The Options as the run was started with, as the driver hands them on.
    flow.options = given.clone();
    RAMDISK_ROUTE.with(|route| route.set(given.recommend_named));
    // A program that asks for each step (the command line): its demo says
    // what a published release says (the space it needs, its version, that
    // it reports when it is up), which the window's demo never did.
    let terminal = given.wait_for_start;
    // ORCHARD_DEMO_START=fails: the first start of the install system
    // doesn't work (the device comes back in its own system instead).
    let mut start_fails = std::env::var("ORCHARD_DEMO_START").as_deref() == Ok("fails");
    let mut start_fails_in_dfu = std::env::var("ORCHARD_DEMO_START").as_deref() == Ok("dfu");
    let mut omarchy_gb = 32;
    // The opening: plugged in running iPadOS.
    // ORCHARD_DEMO_UNPLUGGED=1: nothing is connected at first.
    // ORCHARD_DEMO_RECOVERY=1: plugged in in recovery mode; =again: the
    // first run into DFU mode comes back in recovery.
    // ORCHARD_DEMO_FAILS=1: the first run into DFU mode ends in iPadOS.
    // ORCHARD_DEMO_MODE=dfu|pwned|pongo|linux: found in that mode.
    // ORCHARD_DEMO_SIGNIN=1: the helper app (Dopamine in the Options) asks
    // for an Apple sign-in first.
    let recovery = std::env::var("ORCHARD_DEMO_RECOVERY").ok();
    let mut recovery_fails = recovery.as_deref() == Some("again");
    let mut starts_ipados = std::env::var_os("ORCHARD_DEMO_FAILS").is_some();
    let opening = match std::env::var("ORCHARD_DEMO_MODE").ok().as_deref() {
        Some("dfu") => UsbMode::Dfu,
        Some("pwned") => UsbMode::PwnedDfu,
        Some("pongo") => UsbMode::Pongo,
        Some("linux") => UsbMode::Installed,
        _ if recovery.is_some() => UsbMode::Recovery,
        _ => UsbMode::Normal,
    };
    let wait = if std::env::var_os("ORCHARD_DEMO_UNPLUGGED").is_some() { 9. } else { FOUND_AFTER };
    // The stick: nothing on USB until it is in download mode (1.2's link,
    // then its steps).
    // ORCHARD_DEMO_LOCKED: it was locked when it was plugged in, and
    // doesn't say which device it is until it is unlocked ([`locked`]).
    let locked_how = std::env::var("ORCHARD_DEMO_LOCKED").ok().filter(|_| opening == UsbMode::Normal && !firetv());
    if let Some(how) = &locked_how {
        // (It is on USB from the start: nothing asks to connect one.)
        for (after, event) in locked(how) {
            due.push((at(0.2 + after), event));
        }
    } else if std::env::var_os("ORCHARD_DEMO_SECOND").is_some() && !firetv() {
        // Two devices: USB lists both from the start, the phone says which
        // one it is at once, the iPad three seconds later.
        PHONE_PICKED.store(false, std::sync::atomic::Ordering::Relaxed);
        let other = |name: &str, mode: &str| orchard_flow::Other { name: name.into(), mode: mode.into(), held_by: None };
        due.push((at(wait - 0.1), Event::Others(vec![other("iPad", "ipados"), other("iPhone 4s", "linux")])));
        due.push((at(wait), Event::Attached { device: phone(), mode: UsbMode::Installed }));
        due.push((at(wait), Event::RunsOn { device: phone().id, name: Some("Omarchy A".into()) }));
        due.push((at(wait + 3.), Event::Others(vec![other(&ipad6().name, "ipados"), other("iPhone 4s", "linux")])));
        due.push((at(wait + 3.), attached(opening)));
    } else if !firetv() {
        due.push((at(wait), attached(opening)));
        // The demo's running Linux is a Debian.
        if opening == UsbMode::Installed {
            due.push((at(wait), Event::Runs(Some("Debian".into()))));
        }
    }
    // ORCHARD_DEMO_USED=1: a browser has the device open until it is quit.
    if std::env::var_os("ORCHARD_DEMO_USED").is_some() {
        due.push((at(wait + 0.5), Event::UsedBy(Some((1, "Brave Browser".into())))));
    }
    // ORCHARD_DEMO_USBMUXD=stopped|missing: usbmuxd doesn't answer for the
    // device running iPadOS.
    if let Some(how) = std::env::var("ORCHARD_DEMO_USBMUXD").ok() {
        let problem = match how.as_str() {
            "missing" => orchard_flow::Usbmuxd { installed: false, command: Some("sudo pacman -S --needed usbmuxd".into()) },
            _ => orchard_flow::Usbmuxd { installed: true, command: Some("sudo systemctl restart usbmuxd".into()) },
        };
        due.push((at(wait + 0.5), Event::Usbmuxd(Some(problem))));
    }
    // ORCHARD_DEMO_STORAGE=unreadable: the install system doesn't see the
    // device's own storage; into a disk file it installs as ever.
    let unreadable = std::env::var("ORCHARD_DEMO_STORAGE").as_deref() == Ok("unreadable");
    let mut feed = |flow: Flow, event: Event, due: &mut Vec<(Instant, Event)>, omarchy_gb: &mut u32| -> Flow {
        let on_steps = matches!(flow.state, orchard_flow::State::DownloadSteps { .. });
        let waited_pwned = matches!(flow.state, orchard_flow::State::WaitPwned { .. });
        let (picked, refused) = (flow.chosen.clone(), flow.refusing());
        let was_whole = flow.whole_ipad;
        let hand = flow.hand;
        let (next, effects) = step(app, flow, event);
        observer.stepped(&next);
        // The buttons alone: the scripted device is in DFU mode a moment
        // after its last step is lit.
        if let (Some(now), Some(device)) = (next.hand.filter(|now| Some(*now) != hand), next.state.device()) {
            if now.row + 1 == orchard_flow::recovery::hand_rows(device.sequence).len() {
                due.push((at(0.5), Event::Detached { id: ipad().id }));
                // ORCHARD_DEMO_FAILS: the buttons were missed too, the first time.
                let mode = if std::mem::take(&mut starts_ipados) { UsbMode::Normal } else { UsbMode::Dfu };
                due.push((at(if mode == UsbMode::Dfu { 1. } else { 4. }), attached(mode)));
            }
        }
        // Erased from the install system (asked there, or as agreed before
        // it started): it reads the disk again.
        if !was_whole && next.whole_ipad && matches!(next.state, orchard_flow::State::CreateAccount { .. }) {
            due.push((at(1.), Event::EnvReady { layout: erased_layout() }));
        }
        // The second device was picked: it is the scripted one from here,
        // and runs its Linux.
        if picked.is_none() && next.chosen.as_ref() == Some(&phone().id) {
            PHONE_PICKED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // A tool that takes any device is next, and the other one is still
        // plugged in: the scripted person unplugs it a few seconds after
        // being asked to.
        if next.chosen.is_some() && !refused && next.refusing() {
            due.push((at(5.), Event::Beside(Vec::new())));
        }
        // The fresh start for a disk file chosen since: the scripted person
        // brings the device into pwned DFU mode again.
        if !waited_pwned && next.disk_install && matches!(next.state, orchard_flow::State::WaitPwned { .. }) {
            due.push((at(3.), Event::Detached { id: ipad().id }));
            due.push((at(6.), attached(UsbMode::PwnedDfu)));
        }
        // 5.23: the stick is opened, its points connected and plugged in;
        // a few seconds later it shows up in download mode.
        if !on_steps && matches!(next.state, orchard_flow::State::DownloadSteps { .. }) {
            due.push((at(7.), Event::Attached { device: stick(), mode: UsbMode::PwnedDfu }));
        }
        let fetches = effects.iter().any(|effect| matches!(effect, Effect::Fetch(_)));
        for effect in effects {
            observer.effect(&effect);
            match effect {
                // The run's restart: off USB, then DFU mode after about as
                // long as on the iPad 6 (or recovery again).
                Effect::RestartFromRecovery(_) => {
                    due.push((at(0.4), Event::Detached { id: ipad().id }));
                    let mode = if std::mem::take(&mut recovery_fails) { UsbMode::Recovery } else if std::mem::take(&mut starts_ipados) { UsbMode::Normal } else { UsbMode::Dfu };
                    due.push((at(7.), attached(mode)));
                }
                // Into recovery mode: off USB, then there.
                // ORCHARD_DEMO_TVOS=unreachable: the restart into recovery
                // mode doesn't go (the Apple TV 4K's power cord steps).
                Effect::EnterRecovery(_) if std::env::var("ORCHARD_DEMO_TVOS").as_deref() == Ok("unreachable") => {
                    due.push((at(1.), Event::RecoveryFailed("the device has not trusted this computer".into())));
                    // The power cord out, then back in: DFU mode.
                    due.push((at(12.), Event::Detached { id: ipad().id }));
                    due.push((at(16.), attached(UsbMode::Dfu)));
                }
                // A program that asks: the running Debian wants its user's
                // password first. ORCHARD_DEMO_LINUX=silent: it doesn't
                // answer the first time.
                Effect::RestartLinuxIntoRecovery(_) if next.options.asks_linux_password => {
                    static SILENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if std::env::var("ORCHARD_DEMO_LINUX").as_deref() == Ok("silent") && !SILENT.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        due.push((at(1.5), Event::RecoveryFailed("the device is on USB, but SSH to it did not get in".into())));
                    } else {
                        due.push((at(1.5), Event::LinuxNeedsPassword { user: Some("tablet".into()) }));
                    }
                }
                // Every password but "wrong" is the one.
                Effect::RestartLinuxWithPassword { password, .. } if password.expose() == "wrong" => due.push((at(0.4), Event::LinuxPasswordRefused)),
                Effect::RestartLinuxWithPassword { .. } => {
                    due.push((at(2.4), Event::Detached { id: ipad().id }));
                    due.push((at(5.), attached(UsbMode::Recovery)));
                }
                Effect::EnterRecovery(_) | Effect::RestartLinuxIntoRecovery(_) => {
                    due.push((at(0.6), Event::Detached { id: ipad().id }));
                    due.push((at(4.), attached(UsbMode::Recovery)));
                }
                Effect::InstallHelper(_) | Effect::InstallHelperAgain(_) => {
                    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if std::env::var_os("ORCHARD_DEMO_SIGNIN").is_some() && !ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        due.push((at(1.), Event::HelperNeedsSignIn));
                    } else {
                        due.push((at(4.), Event::HelperInstalled));
                        // The user's taps on the device, then the helper app answers.
                        due.push((at(12.), Event::IpadosReady { layout: ipados_layout() }));
                    }
                }
                Effect::SignIn { .. } => due.push((at(1.5), Event::SignInNeedsCode)),
                Effect::SubmitCode(_) => due.push((at(1.5), Event::SignedIn)),
                ref start @ (Effect::BootIpadosWithOverlay(_) | Effect::ListEntries(_)) if start_fails || start_fails_in_dfu => {
                    // ORCHARD_DEMO_START=dfu, =fails: as for the install
                    // system's start below, for the helper's and the
                    // launcher's. Back in its own iOS the start has failed
                    // at once (the ramdisk's: the runtime's `RunsIos`); its
                    // tool's own word comes long after, and counts for
                    // nothing by then.
                    due.push((at(1.), Event::Detached { id: ipad().id }));
                    if std::mem::take(&mut start_fails_in_dfu) {
                        due.push((at(1.4), Event::ChainFailed(FAILS_IN_DFU.into())));
                        due.push((at(1.7), attached(UsbMode::Dfu)));
                    } else {
                        start_fails = false;
                        due.push((at(3.), attached(UsbMode::Normal)));
                        due.push((at(3.2), Event::RunsIos(ipad().id)));
                        // (A helper that starts iOS itself hears it from its tool.)
                        if matches!(start, Effect::BootIpadosWithOverlay(_)) && next.helper() != Some(orchard_flow::Helper::Ramdisk) {
                            due.push((at(3.2), Event::ChainFailed("it restarted normally instead".into())));
                        }
                        due.push((at(9.), Event::ChainFailed("the tool's time limit is up".into())));
                    }
                }
                Effect::BootIpadosWithOverlay(_) => {
                    // ORCHARD_DEMO_STALL=1: palera1n stalls after checkm8 until "replugged".
                    if std::env::var_os("ORCHARD_DEMO_STALL").is_some() {
                        due.push((at(0.8), Event::BootStalled));
                        due.push((at(3.5), Event::BootResumed));
                    }
                    // ORCHARD_DEMO_RETRY=1: the exploit takes three attempts.
                    if std::env::var_os("ORCHARD_DEMO_RETRY").is_some() {
                        due.push((at(0.6), Event::StartAttempt(2)));
                        due.push((at(1.2), Event::StartAttempt(3)));
                        let log: Vec<String> = ["05:17:10  Setting up the exploit", "05:17:12  UaF race: heuristic strategy failed, setup packet was not accepted (×148)", "05:17:26  Entered initial checkm8 state after 149 steps", "05:17:26  Checkmate!", "05:17:26  Device should now reconnect in download mode", "05:17:33  Entered download mode", "05:17:33  Booting PongoOS..."].iter().map(|l| l.to_string()).collect();
                        for (i, k) in [1usize, 2, 3, 4, 5, 6, 7].into_iter().enumerate() {
                            due.push((at(1.3 + i as f32 * 0.3), Event::StartLog("palera1n".into(), log[..k].to_vec())));
                        }
                    }
                    due.push((at(3.8), Event::BootBooting));
                    due.push((at(1.), Event::Detached { id: ipad().id }));
                    due.push((at(4.), attached(UsbMode::Normal)));
                    due.push((at(5.), Event::IpadosReady { layout: ipados_layout() }));
                }
                Effect::EnterKdfu { password: None, .. } if std::env::var("ORCHARD_DEMO_KDFU").as_deref() == Ok("password") => due.push((at(2.), Event::KdfuNeedsPassword)),
                Effect::EnterKdfu { .. } => {
                    due.push((at(3.), Event::Detached { id: ipad().id }));
                    due.push((at(7.), attached(UsbMode::PwnedDfu)));
                }
                Effect::RefreshLayout => due.push((at(1.), Event::IpadosReady { layout: ipados_layout() })),
                // Renamed: the iPad restarts into normal iPadOS; the round into
                // DFU mode and the start follow as after Continue.
                Effect::RenameSnapshot { .. } => {
                    SNAPSHOT_RENAMED.store(true, std::sync::atomic::Ordering::Relaxed);
                    due.push((at(2.), Event::SnapshotRenamed));
                    due.push((at(3.), Event::Detached { id: ipad().id }));
                    due.push((at(6.), attached(UsbMode::Normal)));
                }
                Effect::RemoveSnapshot { .. } => {
                    SNAPSHOT_GONE.store(true, std::sync::atomic::Ordering::Relaxed);
                    due.push((at(4.), Event::IpadosReady { layout: ipados_layout() }));
                }
                // A resize to a size in bytes (the terminal's storage screen):
                // the shrink in fifty steps over five seconds, then done.
                // The size it has: nothing to do, said at once.
                Effect::Resize { ipados_bytes } => {
                    let layout = ipados_layout();
                    let (before, total) = (layout.bytes().ipados, layout.bytes().total);
                    *omarchy_gb = (total.saturating_sub(ipados_bytes) / 1_000_000_000) as u32;
                    // ORCHARD_DEMO_SPLIT=interrupted: the device restarts a
                    // fifth of the way in, once ([`interrupted`]).
                    if split_interrupts(before, ipados_bytes) {
                        for (after, event) in interrupted(before, ipados_bytes, total) {
                            due.push((at(after), event));
                        }
                    } else if ipados_bytes == before && layout.outside.is_empty() {
                        due.push((at(0.5), Event::SplitUnchanged));
                        due.push((at(0.6), Event::SplitFinished { ok: true }));
                    } else {
                        SPLIT.store(true, std::sync::atomic::Ordering::Relaxed);
                        RESIZED.store(ipados_bytes, std::sync::atomic::Ordering::Relaxed);
                        for i in 0..=50u64 {
                            let measured = if before > ipados_bytes { before - (before - ipados_bytes) * i / 50 } else { ipados_bytes };
                            let progress = orchard_flow::SplitProgress { before_bytes: before, target_bytes: ipados_bytes, measured_bytes: measured, step_target_bytes: None, step_from_bytes: None, confirmed_at: None, started_at: None, step_started_at: None };
                            due.push((at(0.1 * i as f32), Event::SplitProgress(progress)));
                        }
                        due.push((at(5.2), Event::SplitFinished { ok: true }));
                    }
                }
                // The locked device, reconnected by software: back in
                // usbmuxd or not, then unlocked (and replugged) by the person.
                Effect::Reconnect { port } => {
                    for (after, event) in reconnected(locked_how.as_deref().unwrap_or("dropped"), &port) {
                        due.push((at(after), event));
                    }
                }
                // An interrupted resize goes on, at the size approved: from
                // where it had got to its end.
                Effect::ContinueSplit { apfs_bytes, splittable_bytes } => {
                    let from = interrupted_at(u64::from(ipados_layout().ipados_gb) * 1_000_000_000, apfs_bytes);
                    *omarchy_gb = (splittable_bytes.saturating_sub(apfs_bytes) / 1_000_000_000) as u32;
                    SPLIT.store(true, std::sync::atomic::Ordering::Relaxed);
                    RESIZED.store(apfs_bytes, std::sync::atomic::Ordering::Relaxed);
                    for i in 0..=30u64 {
                        let measured = from - from.saturating_sub(apfs_bytes) * i / 30;
                        let progress = orchard_flow::SplitProgress { before_bytes: from, target_bytes: apfs_bytes, measured_bytes: measured, step_target_bytes: None, step_from_bytes: None, confirmed_at: None, started_at: None, step_started_at: None };
                        due.push((at(0.1 * i as f32), Event::SplitProgress(progress)));
                    }
                    due.push((at(3.2), Event::SplitFinished { ok: true }));
                }
                // The running Debian lists its storage: the disk
                // ORCHARD_DEMO_ENV names (none: it can't be read).
                // (Read while the list and the release are: it is there
                // half a second and more after them, and said as read.)
                Effect::ReadStorage(_) => due.push((at(READS_STORAGE), Event::StorageRead(storage()))),
                // Cancelled: nothing more of the shrink comes, iPadOS is as
                // it was, and the device restarts into it.
                Effect::CancelSplit => {
                    due.retain(|(_, event)| !matches!(event, Event::SplitProgress(_) | Event::SplitFinished { .. } | Event::SplitUnchanged));
                    SPLIT.store(false, std::sync::atomic::Ordering::Relaxed);
                    RESIZED.store(0, std::sync::atomic::Ordering::Relaxed);
                    due.push((at(1.5), Event::SplitCancelled));
                    due.push((at(2.), Event::Detached { id: ipad().id }));
                    due.push((at(6.), attached(UsbMode::Normal)));
                }
                // Out of the temporary iPadOS or the ramdisk for the round
                // into DFU mode: off USB, then its own system.
                Effect::RestartIpad if matches!(next.state, orchard_flow::State::DfuAgain { seen: None, .. }) => {
                    due.push((at(1.), Event::Detached { id: ipad().id }));
                    due.push((at(5.), attached(UsbMode::Normal)));
                }
                Effect::StartSplit { omarchy_gb: gb } => {
                    *omarchy_gb = gb;
                    // ORCHARD_DEMO_REFUSE=1: the first split is refused, to see that screen.
                    static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if std::env::var_os("ORCHARD_DEMO_REFUSE").is_some() && !REFUSED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        due.push((at(1.), Event::SplitRefused("The requested size exceeds the contiguous space available after APFS.".into())));
                        due.push((at(2.), Event::IpadosReady { layout: ipados_layout() }));
                    } else {
                        SPLIT.store(true, std::sync::atomic::Ordering::Relaxed);
                        // The companion's progress every few seconds: steps of
                        // a fifth of the shrink, each confirmed as it ends.
                        // ORCHARD_DEMO_SPLIT=held: it stays at 8.11b's moment
                        // (12 minutes in, 12.4 of 32 GB released) and doesn't end.
                        let layout = ipados_layout();
                        let before = u64::from(layout.ipados_gb) * 1_000_000_000;
                        let target = u64::from(layout.total_gb.saturating_sub(gb)) * 1_000_000_000;
                        let now = orchard_flow::progress::unix_now();
                        let progress = |measured: u64, step: u64, ran: u64| orchard_flow::SplitProgress {
                            before_bytes: before,
                            target_bytes: target,
                            measured_bytes: measured,
                            step_target_bytes: Some(step.max(target)),
                            step_from_bytes: None,
                            confirmed_at: Some(now + ran.saturating_sub(4)),
                            started_at: Some(now),
                            step_started_at: Some(now + ran),
                        };
                        if before > target && std::env::var("ORCHARD_DEMO_SPLIT").as_deref() == Ok("held") {
                            let measured = before - (before - target) * 31 / 80;
                            due.push((at(1.), Event::SplitProgress(orchard_flow::SplitProgress { started_at: Some(now - 12 * 60), confirmed_at: Some(now - 3), ..progress(measured, measured - (before - target) * 21 / 320, 0) })));
                        } else {
                            if before > target {
                                let fifth = (before - target) / 5;
                                for i in 0..4u64 {
                                    due.push((at(1. + 1.75 * i as f32), Event::SplitProgress(progress(before - fifth * i, before - fifth * (i + 1), 2 * i))));
                                }
                            }
                            due.push((at(8.), Event::SplitFinished { ok: true }));
                        }
                    }
                }
                // The stick: its install system through the boot ROM and
                // Amazon's preloader, about 17 s from download mode, while
                // the account is typed.
                Effect::BootInstallEnv(_) if firetv() && !next.disk_install => {
                    due.push((at(1.5), Event::Detached { id: stick().id }));
                    due.push((at(15.), attached(UsbMode::Install)));
                    let layout = Layout { total_gb: 8, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] };
                    due.push((at(17.), Event::EnvReady { layout }));
                }
                Effect::BootInstallEnv(_) => {
                    if std::env::var_os("ORCHARD_DEMO_STALL").is_some() {
                        due.push((at(0.8), Event::BootStalled));
                        due.push((at(2.5), Event::BootResumed));
                    }
                    // ORCHARD_DEMO_START=dfu: the first start fails with the
                    // device still in DFU mode, where it enumerates anew
                    // right after (an exploit's resets): nothing may start
                    // again by itself.
                    if std::mem::take(&mut start_fails_in_dfu) {
                        due.push((at(1.), Event::Detached { id: ipad().id }));
                        due.push((at(1.4), Event::ChainFailed(FAILS_IN_DFU.into())));
                        due.push((at(1.7), attached(UsbMode::Dfu)));
                        continue;
                    }
                    due.push((at(1.), Event::Detached { id: ipad().id }));
                    if std::mem::take(&mut start_fails) {
                        due.push((at(3.), attached(UsbMode::Normal)));
                        continue;
                    }
                    // ORCHARD_DEMO_LOST=1: it comes back only once its plug
                    // was put in again.
                    let lost = if std::env::var_os("ORCHARD_DEMO_LOST").is_some() { 22. } else { 0. };
                    if lost > 0. {
                        due.push((at(5.), Event::Timeout));
                    }
                    due.push((at(3. + lost), attached(UsbMode::Install)));
                    // Its own storage doesn't come up (the real one gives
                    // up after 30 s).
                    if unreadable && !next.disk_install {
                        due.push((at(6. + lost), Event::StorageUnreadable { device: ipad().id, why: "Storage did not come up within 30 s".into() }));
                        continue;
                    }
                    // A disk file: new, and all of it room.
                    if next.disk_install {
                        let name = next.release.as_ref().map_or("omarchy-a", |release| release.name.as_str());
                        due.push((at(4. + lost), Event::DiskFile(crate::disk_file::default_path(name, &ipad().board).display().to_string())));
                        let bytes = 32_000_000_000 - orchard_flow::BOOT_BYTES;
                        let goes = orchard_flow::Goes { bytes, replaces: None, boot: None };
                        let layout = Layout { total_gb: 32, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: Some(goes), outside_bytes: 0, stays: vec![] };
                        due.push((at(5. + lost), Event::EnvReady { layout }));
                        continue;
                    }
                    // iPadOS erased (8.21): the whole disk is room.
                    let layout = if next.whole_ipad {
                        erased_layout()
                    } else {
                        env_layout(*omarchy_gb)
                    };
                    due.push((at(5. + lost), Event::EnvReady { layout }));
                }
                // The stick: its backup to this computer first, then the eMMC;
                // it finishes in its install system and is unplugged.
                Effect::StartInstall(_) if firetv() && !next.disk_install => {
                    for i in 1..=20u8 {
                        due.push((at(i as f32 * 0.3), Event::BackupProgress(i * 5)));
                    }
                    for i in 1..=50u8 {
                        due.push((at(6.5 + i as f32 * 0.3), Event::InstallProgress(i * 2)));
                    }
                    due.push((at(22.), Event::Streamed));
                    for (i, s) in ["filesystem", "firmware", "account", "kernel", "entry", "sync"].iter().enumerate() {
                        due.push((at(22.5 + i as f32), Event::InstallStep((*s).into())));
                    }
                    due.push((at(28.5), Event::InstallFinished { ok: true }));
                    due.push((at(29.5), Event::Detached { id: stick().id }));
                }
                // The install system that runs was started for the device's
                // own storage: it has no disk program, and says so.
                // (The stick's lets this computer in, and takes the program.)
                Effect::OpenInstall(_) if firetv() => {
                    let name = next.release.as_ref().map_or("omarchy-a", |release| release.name.as_str());
                    due.push((at(2.), Event::DiskFile(crate::disk_file::default_path(name, &ipad().board).display().to_string())));
                    let goes = orchard_flow::Goes { bytes: 32_000_000_000 - orchard_flow::BOOT_BYTES, replaces: None, boot: None };
                    let layout = Layout { total_gb: 32, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: Some(goes), outside_bytes: 0, stays: vec![] };
                    due.push((at(3.), Event::EnvReady { layout }));
                }
                Effect::OpenInstall(id) => due.push((at(0.8), Event::NoDiskInterface(id))),
                Effect::StartInstall(_) => {
                    for i in 1..=50u8 {
                        due.push((at(i as f32 * 0.3), Event::InstallProgress(i * 2)));
                    }
                    due.push((at(15.5), Event::Streamed));
                    for (i, s) in ["filesystem", "firmware", "account", "kernel", "entry", "sync"].iter().enumerate() {
                        due.push((at(16. + i as f32), Event::InstallStep((*s).into())));
                    }
                    due.push((at(22.), Event::InstallFinished { ok: true }));
                    due.push((at(23.), Event::Detached { id: ipad().id }));
                    due.push((at(26.), attached(UsbMode::Installed)));
                    // The installed system: its name for ssh as it starts,
                    // and three seconds later its word that it is up.
                    if terminal {
                        due.push((at(22.1), Event::SshName("ipad".into())));
                        due.push((at(25.), Event::SystemReady));
                    }
                }
                // The launcher: m1n1 lists what's installed (ORCHARD_DEMO_ENTRIES:
                // how many, default 3; 0 shows "nothing to start").
                Effect::ListEntries(_) => {
                    let n: usize = std::env::var("ORCHARD_DEMO_ENTRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
                    let names = [("Omarchy A", "6.12.4"), ("Omarchy A", "6.12.3"), ("Minimal Alpine", "6.11.9"), ("Alpine Linux", "6.12.1"), ("Arch Linux ARM", "6.12.4"), ("Debian", "6.1.119"), ("Fedora", "6.11.10")];
                    let entries = (0..n)
                        .map(|i| {
                            let (title, kernel) = names[i % names.len()];
                            orchard_flow::Entry { id: format!("entry-{i}"), title: title.into(), kernel: kernel.into(), default: i == 0 }
                        })
                        .collect();
                    due.push((at(4.), Event::EntriesListed(entries)));
                }
                // m1n1 took the start command: it carries on by itself.
                Effect::BootEntry(_) => due.push((at(1.5), Event::EntryStarted)),
                Effect::Quit => observer.quit(),
                // The root's fetch reads the release first, as the executor does.
                Effect::Fetch(asset @ orchard_flow::Asset::RootImage) => {
                    // (Said with the choice it is read for: one made in the
                    // meantime doesn't take it.)
                    // A terminal's release takes as long as a published
                    // one's manifest does (READS): its run says that it
                    // is read, as the approved recordings have it.
                    let reads = if terminal { READS_RELEASE } else { 0.3 };
                    if let Some(release) = release_of(&next, &systems, terminal) {
                        let space = if terminal { space() } else { next.space };
                        match next.system.clone() {
                            Some(system) => due.push((at(reads), Event::ReleaseOf { system, space, release })),
                            None => {
                                if terminal {
                                    due.push((at(reads), Event::Space(space)));
                                }
                                due.push((at(reads), Event::Release(release)));
                            }
                        }
                    }
                    due.push((at(reads + 0.2), Event::AssetReady(asset)));
                }
                Effect::Fetch(asset) => due.push((at(0.5), Event::AssetReady(asset))),
                Effect::FetchSystems => {
                    // A link's system: its name and wordmark as the list comes in.
                    if let Some(d) = next.only_system.as_ref().and_then(|id| crate::distributions::find(&systems, id)) {
                        orchard_flow::set_system_name(&d.system.name);
                        observer.system(d);
                    }
                    // A terminal that asks for the system has its list
                    // only after the device was found, and READS later:
                    // its run says that the list is read.
                    let after = match (listed, terminal) {
                        (true, _) => 0.,
                        (false, true) => FOUND_AFTER + READS,
                        (false, false) => 0.8,
                    };
                    due.push((at(after), Event::Systems(systems.iter().map(|d| d.system.clone()).collect())));
                }
                Effect::UseSystem(chosen) => {
                    if let Some(d) = crate::distributions::find(&systems, &chosen.id) {
                        orchard_flow::set_system_name(&d.system.name);
                        observer.system(d);
                    }
                }
                _ => {}
            }
        }
        // A round that begins in the install system: the user restarts the
        // device, and iPadOS comes up.
        // (Not where the round is the buttons' run from there: its
        // countdown ends in DFU mode.)
        // Nor a running Linux that the program restarts itself: it waits
        // at Start, at its password or at "doesn't answer", for the person.
        let waits = matches!(next.state, orchard_flow::State::DfuAgain { seen: Some(mode), recovery: None, by_hand: false, .. } if restarts_by_itself(mode, &next.options));
        if waits && !due.iter().any(|(_, e)| matches!(e, Event::Attached { .. })) {
            due.push((at(4.), Event::Detached { id: ipad().id }));
            due.push((at(8.), attached(UsbMode::Normal)));
        }
        // ORCHARD_DEMO_SLOW=SECONDS: each step that fetches takes that long
        // before the program hears of it, as on a slow computer or line.
        if let Some(slow) = std::env::var("ORCHARD_DEMO_SLOW").ok().and_then(|s| s.parse().ok()).filter(|_| fetches) {
            std::thread::sleep(Duration::from_secs_f32(slow));
        }
        observer.changed(&next);
        next
    };
    flow = feed(flow, Event::Started, &mut due, &mut omarchy_gb);
    // The flow's timer, as the driver keeps it: started anew whenever its
    // state or its name changes, fired once.
    let key = |flow: &Flow| (std::mem::discriminant(&flow.state), flow.timer().map(|(name, _)| name));
    let mut waiting = (key(&flow), Instant::now(), false);
    // Off USB during a start, as the driver counts it; the demo's "long"
    // is 3 s, so that its lost start (ORCHARD_DEMO_LOST) asks for the plug
    // as soon as the start is slow.
    let mut away: Option<Instant> = None;
    loop {
        if key(&flow) != waiting.0 {
            waiting = (key(&flow), Instant::now(), false);
        }
        match flow.away_timer() {
            Some(after) if away.get_or_insert_with(Instant::now).elapsed() >= after.min(Duration::from_secs(3)) => {
                away = None;
                flow = feed(flow, Event::AwayLong, &mut due, &mut omarchy_gb);
                continue;
            }
            Some(_) => {}
            None => away = None,
        }
        if let Some((_, after)) = flow.timer() {
            if !waiting.2 && waiting.1.elapsed() >= after {
                waiting.2 = true;
                flow = feed(flow, Event::Timeout, &mut due, &mut omarchy_gb);
                continue;
            }
        }
        due.sort_by_key(|(when, _)| *when);
        while due.first().is_some_and(|(when, _)| *when <= Instant::now()) {
            let (_, event) = due.remove(0);
            flow = feed(flow, event, &mut due, &mut omarchy_gb);
        }
        match input.recv_timeout(Duration::from_millis(50)) {
            Ok(Event::QuitUser) => due.push((at(1.), Event::UsedBy(None))),
            Ok(event) => flow = feed(flow, event, &mut due, &mut omarchy_gb),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}


#[cfg(test)]
mod terminal_tests {
    use super::*;

    /// 10. A demo's Connect line offers no Fire TV Stick before its device
    /// attaches ("(f: Fire TV Stick)" comes from the boards the flow is
    /// given): only the demo that plays the stick has it, by its board.
    #[test]
    fn only_the_sticks_demo_offers_the_stick_on_connect() {
        assert!(download_boards(false).is_empty());
        let offered = download_boards(true);
        assert_eq!(offered.iter().map(|d| d.board.as_str()).collect::<Vec<_>>(), ["tank"]);
        assert!(offered[0].id.0.is_empty(), "not seen yet");
        // The flow takes the steps for it by that board, and for no other.
        let flow = Flow { download_boards: offered, ..Flow::new() };
        let (flow, _) = orchard_flow::step(App::Installer, flow, Event::DownloadSteps("tank".into()));
        assert!(matches!(flow.state, State::DownloadSteps { .. }), "{:?}", flow.state);
        let plain = Flow { download_boards: download_boards(false), ..Flow::new() };
        let (plain, _) = orchard_flow::step(App::Installer, plain, Event::DownloadSteps("tank".into()));
        assert!(matches!(plain.state, State::Connect), "{:?}", plain.state);
    }

    /// A resize interrupted by a restart, played through the flow: it asks
    /// to go on, and continues at the size approved once the helper is
    /// back, to its end.
    #[test]
    fn an_interrupted_resize_is_continued_at_the_size_approved() {
        const GB: u64 = 1_000_000_000;
        let options = Options { wait_for_start: false, recommend_named: true, only_room: true, ..Options::default() };
        let id = ipad().id;
        let layout = ipados_layout();
        let mut device = seen(UsbMode::Dfu);
        device.routes.access.insert(0, Access { named: true, helper: Helper::Ramdisk, versions: vec![(Version(12, 0, 0), None)] });
        let mut flow = Flow { options, ..Flow::new() };
        let mut effects = Vec::new();
        let feed = |flow: Flow, events: Vec<Event>, effects: &mut Vec<Effect>| {
            events.into_iter().fold(flow, |flow, event| {
                let (next, more) = step(App::Installer, flow, event);
                effects.extend(more);
                next
            })
        };
        flow = feed(flow, vec![Event::Started, Event::Attached { device: device.clone(), mode: UsbMode::Dfu }, Event::Continue, Event::IpadosReady { layout: layout.clone() }], &mut effects);
        flow = feed(flow, vec![Event::SetIpadosBytes(64 * GB), Event::Approve(true), Event::Continue], &mut effects);
        assert!(effects.contains(&Effect::Resize { ipados_bytes: 64 * GB }));
        // The restart, as the script plays it.
        let script = interrupted(128 * GB, 64 * GB, 128 * GB);
        assert!(script.windows(2).all(|pair| pair[0].0 <= pair[1].0), "in order");
        flow = feed(flow, script.into_iter().map(|(_, event)| event).collect(), &mut effects);
        let State::SplitInterrupted { record, .. } = &flow.state else { panic!("{:?}", flow.state) };
        assert_eq!((record.approved_apfs_bytes, record.apfs_bytes), (64 * GB, interrupted_at(128 * GB, 64 * GB)));
        // Go on: the round into DFU mode, the helper again, and the resize
        // continues without a question.
        effects.clear();
        flow = feed(flow, vec![Event::Continue, Event::Detached { id: id.clone() }, Event::Attached { device, mode: UsbMode::Dfu }, attached(UsbMode::Normal), Event::IpadosReady { layout }], &mut effects);
        assert!(matches!(flow.state, State::Splitting { .. }), "{:?}", flow.state);
        assert!(effects.contains(&Effect::ContinueSplit { apfs_bytes: 64 * GB, splittable_bytes: 128 * GB }), "{effects:?}");
        let flow = feed(flow, vec![Event::SplitFinished { ok: true }], &mut effects);
        assert!(matches!(flow.state, State::SplitDone { .. }));
    }

    /// The locked device's script, played through the flow of a program
    /// that reconnects such a device: what is asked of the person in each
    /// of its three ways, and that it is found once it answers.
    #[test]
    fn a_locked_device_is_unlocked_reconnected_or_replugged() {
        use orchard_flow::Silent;
        let play = |how: &str| {
            let options = Options { reconnects: true, wait_for_start: true, ..Options::default() };
            let (mut flow, _) = step(App::Launcher, Flow { options, ..Flow::new() }, Event::Started);
            let mut asked = Vec::new();
            let mut script: std::collections::VecDeque<(f32, Event)> = locked(how).into();
            while let Some((_, event)) = script.pop_front() {
                let (next, effects) = step(App::Launcher, flow, event);
                flow = next;
                for effect in effects {
                    if let Effect::Reconnect { port } = effect {
                        assert_eq!(port, LOCKED_AT);
                        script.extend(reconnected(how, &port));
                    }
                }
                if let Some(silent) = &flow.silent {
                    if asked.last() != Some(&silent.what) {
                        asked.push(silent.what);
                    }
                }
            }
            assert!(matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }) && flow.silent.is_none(), "{how}: {:?}", flow.state);
            asked
        };
        assert_eq!(play("1"), [Silent::Unlock]);
        assert_eq!(play("dropped"), [Silent::Unlock, Silent::Reconnecting, Silent::Unlock]);
        assert_eq!(play("replug"), [Silent::Unlock, Silent::Reconnecting, Silent::Replug]);
        assert_eq!(locked_at(false).product.as_deref(), Some("iPad"));
    }

    /// A running Linux that the program restarts itself is left alone by
    /// the script while its questions are up (the password, "doesn't
    /// answer"); the install system and a loader are restarted by hand.
    #[test]
    fn nothing_restarts_a_running_linux_behind_its_questions() {
        let restarts = orchard_flow::Options { restart_linux: true, ..Default::default() };
        let enters = orchard_flow::Options { stop_in_dfu: true, ..Default::default() };
        let leaves = orchard_flow::Options::default();
        assert!(!restarts_by_itself(UsbMode::Installed, &restarts) && !restarts_by_itself(UsbMode::Installed, &enters));
        assert!(restarts_by_itself(UsbMode::Installed, &leaves));
        for mode in [UsbMode::Install, UsbMode::Pongo, UsbMode::M1n1] {
            assert!(restarts_by_itself(mode, &restarts) && restarts_by_itself(mode, &leaves), "{mode:?}");
        }
        for mode in [UsbMode::Normal, UsbMode::Dfu, UsbMode::Recovery] {
            assert!(!restarts_by_itself(mode, &leaves), "{mode:?}");
        }
    }
    use orchard_flow::recovery::Phase;
    use orchard_flow::{Options, State};

    /// The terminal as the demo's frontend: every flow and every effect.
    struct Told(Sender<Result<Flow, Effect>>);
    impl Observer for Told {
        fn changed(&mut self, flow: &Flow) {
            let _ = self.0.send(Ok(flow.clone()));
        }
        fn effect(&mut self, effect: &Effect) {
            let _ = self.0.send(Err(effect.clone()));
        }
        fn problem(&mut self, _message: &str) {}
        // The demo's thread outlives the test: it never ends the test run.
        fn quit(&mut self) {}
    }

    /// One run of the script as the terminal's install drives it, with
    /// nothing but the flow's events: the ramdisk route recommended and
    /// fetched ahead, the round into DFU mode, the resize to a size in
    /// bytes, the restart into iOS for the install's round, the room it
    /// made as the install system finds it, and Quit in recovery mode.
    /// (About 40 s: the script's pauses are the real ones.)
    #[test]
    fn the_terminals_resize_by_the_ramdisk_route_plays_to_its_end() {
        const GB: u64 = 1_000_000_000;
        let given = Options { wait_for_start: true, recommend_named: true, settles_storage: true, leaves_recovery: true, ..Options::default() };
        let (events, input) = std::sync::mpsc::channel();
        let (told, heard) = std::sync::mpsc::channel();
        let back = events.clone();
        std::thread::spawn(move || run(App::Installer, false, Some("omarchy-a".into()), false, None, given, Told(told), input, back));
        let mut effects: Vec<Effect> = Vec::new();
        // Waits for a flow `there` holds for; at Ready of a guided run it
        // presses Start, as the person does.
        let until = |what: &str, most: u64, effects: &mut Vec<Effect>, there: &dyn Fn(&Flow) -> bool| -> Flow {
            let deadline = Instant::now() + Duration::from_secs(most);
            let mut pressed = false;
            loop {
                let left = deadline.checked_duration_since(Instant::now()).unwrap_or_else(|| panic!("{what}: not within {most} s"));
                match heard.recv_timeout(left) {
                    Ok(Err(effect)) => effects.push(effect),
                    Ok(Ok(flow)) if there(&flow) => return flow,
                    Ok(Ok(flow)) => {
                        let ready = flow.state.recovery().is_some_and(|run| matches!(run.phase, Phase::Ready { .. }));
                        if ready && !std::mem::replace(&mut pressed, true) {
                            events.send(Event::Continue).unwrap();
                        }
                    }
                    Err(_) => panic!("{what}: not within {most} s"),
                }
            }
        };
        // Found in iOS: the ramdisk is the helper, and its files are on
        // their way before anything is asked.
        let found = until("found", 10, &mut effects, &|flow| matches!(flow.state, State::Found { .. }) && !flow.system_open() && flow.release.is_some());
        assert_eq!(found.helper(), Some(Helper::Ramdisk));
        // What a published release says, for the terminal: the space it
        // needs and recommends, its version, that it reports when it is up.
        assert_eq!((found.space.minimum_gb(), found.space.recommended_gb()), (8, 16));
        assert_eq!(found.release.as_ref().map(|r| (r.name.as_str(), r.version.as_str(), r.ready, r.account_user.as_deref())), Some(("Omarchy A", RELEASE_VERSION, true, Some("tablet"))));
        // The window's demo says none of it, as before.
        let window = release_of(&found, &demo_systems(), false).unwrap();
        assert!(window.version.is_empty() && !window.ready);
        assert!(!play("no such case"));
        assert!(found.erase_offered(App::Installer));
        assert!(effects.contains(&Effect::Fetch(orchard_flow::Asset::Ramdisk)) && effects.contains(&Effect::Fetch(orchard_flow::Asset::Chain)), "{effects:?}");
        // Make room: the round waits for Start, then recovery mode, the
        // guided run, DFU mode, the ramdisk, the storage.
        events.send(Event::Continue).unwrap();
        let round = until("the round", 10, &mut effects, &|flow| matches!(flow.state, State::DfuAgain { awaits_start: true, .. }));
        assert!(!round.refusing());
        events.send(Event::Continue).unwrap();
        let split = until("the storage", 45, &mut effects, &|flow| matches!(flow.state, State::ChooseSplit { .. }) && flow.companion);
        let State::ChooseSplit { layout, .. } = &split.state else { unreachable!() };
        assert_eq!((layout.bytes().total, layout.least_ipados(false)), (128 * GB, 41 * GB + orchard_flow::HEADROOM_BYTES));
        assert!(effects.iter().any(|e| matches!(e, Effect::BootIpadosWithOverlay(_))) && !effects.contains(&Effect::Fetch(orchard_flow::Asset::Overlay)));
        // 63.5 GB for iOS, exactly.
        for event in [Event::SetIpadosBytes(63_500_000_000), Event::Approve(true), Event::Continue] {
            events.send(event).unwrap();
        }
        let done = until("the resize", 20, &mut effects, &|flow| matches!(flow.state, State::SplitDone { .. }));
        assert!(effects.contains(&Effect::Resize { ipados_bytes: 63_500_000_000 }) && !effects.iter().any(|e| matches!(e, Effect::StartSplit { .. })));
        assert!(!done.split_unchanged && done.unasked(App::Installer) == Some(Event::Continue));
        // On to the install: out of the ramdisk into iOS, and its round.
        events.send(Event::Continue).unwrap();
        until("back in iOS", 15, &mut effects, &|flow| matches!(flow.state, State::DfuAgain { why: orchard_flow::Again::Install, seen: Some(UsbMode::Normal), awaits_start: true, .. }));
        assert!(effects.contains(&Effect::RestartIpad));
        // The install system will find the room that was made.
        let env = env_layout(64);
        assert_eq!((env.total_gb, env.ipados_gb, env.outside_bytes), (128, 63, 64_500_000_000));
        assert!(env.goes.is_some() && env.erased().is_empty() && env.has_room(&orchard_flow::Space::default()));
        // Start, and then Quit with it in recovery mode: restarted first.
        events.send(Event::Continue).unwrap();
        until("recovery mode", 15, &mut effects, &|flow| matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Recovery), recovery: Some(_), .. }));
        effects.clear();
        events.send(Event::Quit).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !effects.contains(&Effect::Quit) {
            match heard.recv_timeout(deadline.checked_duration_since(Instant::now()).expect("Quit: not within 5 s")) {
                Ok(Err(effect)) => effects.push(effect),
                Ok(Ok(_)) => {}
                Err(_) => panic!("Quit: not within 5 s"),
            }
        }
        assert!(matches!(effects[..], [Effect::RestartFromRecovery(_), Effect::Quit]), "{effects:?}");
    }
}

#[cfg(test)]
mod list_tests {
    /// The demo's offline list is orchard's: the same systems in the same
    /// order, with the same channels (Omarchy A starting on edge) and the
    /// same architectures. Read from the orchard checkout ORCHARD_TEST_DATA
    /// names, as the other data tests do.
    #[test]
    fn the_demo_lists_what_orchard_lists() {
        let Ok(data) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let real = crate::distributions::parse(&std::fs::read_to_string(std::path::Path::new(&data).join("distributions.toml")).unwrap()).unwrap();
        let demo = crate::distributions::parse(super::DEMO_LIST).unwrap();
        let shape = |l: &[crate::distributions::Distribution]| l.iter().map(|d| (d.system.clone(), d.repository.clone(), d.tags.clone())).collect::<Vec<_>>();
        assert_eq!(shape(&demo), shape(&real));
        assert_eq!(super::demo_systems()[0].system.pick(None), orchard_flow::Channel::Edge);
    }
}
