//! The demo's seal, in a process of its own (it is for the whole process,
//! and there is no way back): once a demo is on, USB, usbmuxd, the hub's
//! switch and every download refuse, and say who asked.
use std::path::Path;
use std::time::Duration;

#[test]
fn a_demo_touches_no_usb_no_usbmuxd_and_no_network() {
    // Before: nothing is sealed.
    assert!(!orchard_usb::guard::sealed() && !orchard_cache::guard::sealed());
    orchard_runtime::demo::seal();
    assert!(orchard_usb::guard::sealed() && orchard_cache::guard::sealed());
    let here = "crates/runtime/tests/sealed.rs:";
    let device = orchard_usb::Device { mode: orchard_usb::Mode::Normal, system: None, location: "0x1130000".into(), address: 1, product: None, identity: Default::default(), approval_pending: false };

    // USB: listing, the hub's switch, a reset.
    let listed = orchard_usb::list().unwrap_err();
    assert_eq!(listed.kind, orchard_usb::Kind::Unsupported);
    assert!(listed.detail.starts_with("a demo is running: listing USB devices is not done (asked at ") && listed.detail.contains(here), "{listed}");
    let switched = orchard_usb::replug("0x1130000").unwrap_err();
    assert!(switched.detail.contains("switching a USB port") && switched.detail.contains(here), "{switched}");
    let reset = orchard_usb::reset_device(&device).unwrap_err();
    assert!(reset.detail.contains("resetting a USB device") && reset.detail.contains(here), "{reset}");
    // What the driver's silent-device code asks of this computer.
    use orchard_runtime::silent::Usb;
    assert!(orchard_runtime::silent::Host.at("0x1130000").is_none());
    assert!(orchard_runtime::silent::Host.replug("0x1130000").is_err());
    assert_eq!(orchard_runtime::silent::Host.listed("00008030-AB"), None, "usbmuxd is not asked");

    // Every way of opening a device, also those that go by other paths
    // (Samsung's download mode, m1n1's proxy).
    let odin = orchard_usb::odin::Odin::open(&device).err().expect("refused");
    assert!(odin.detail.contains("a demo is running") && odin.detail.contains(here), "{odin}");
    let proxy = orchard_usb::m1n1::Proxy::open(&device).err().expect("refused");
    assert!(proxy.detail.contains("a demo is running") && proxy.detail.contains(here), "{proxy}");
    // The programs a start runs on this computer (palera1n, gaster,
    // checkra1n) go against a device on USB: none is started.
    let tool = orchard_device::host::refused_in_demo("gaster").unwrap_err();
    assert_eq!((tool.code, tool.message.as_str()), (orchard_cache::Code::Refused, "a demo is running: gaster is not started on this computer"));

    // usbmuxd, the system's.
    let socket = Path::new(orchard_runtime::usbmux::SOCKET);
    let asked = orchard_runtime::usbmux::devices(socket).unwrap_err();
    assert!(asked.message.contains("a demo is running: asking usbmuxd is not done") && asked.message.contains(here), "{asked}");
    assert!(!orchard_runtime::usbmux::answers(socket));
    assert_eq!(orchard_runtime::usbmux::problem(), None);

    // Every download: the agent all of them are made with, and a remote file.
    let url = "https://example.invalid/file.bin";
    let agent = orchard_cache::http::agent(url, Duration::from_secs(1)).unwrap_err();
    assert_eq!(agent.code, orchard_cache::Code::Refused);
    assert!(agent.message.contains(&format!("reading {url} is not done")) && agent.message.contains(here), "{agent}");
    let Err(new) = orchard_cache::http::Http::new(url, 10, Duration::from_secs(1)) else { panic!("refused") };
    assert!(new.message.contains(here), "{new}");
    let Err(probed) = orchard_cache::http::Http::probe(url, Duration::from_secs(1)) else { panic!("refused") };
    assert!(probed.message.contains(here), "{probed}");

    // The release a program reads from the executor itself (the command
    // line's loop for scripts: no terminal, --json, --yes): the demo's
    // own, with the facts its flow shows, nothing read and nothing cached.
    let cache = std::env::temp_dir().join(format!("orchard-sealed-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let mut options = orchard_runtime::driver::Options::new(orchard_flow::App::Installer);
    options.cache = cache.clone();
    options.system = Some("omarchy-a".into());
    let (tx, _heard) = std::sync::mpsc::channel();
    let executor = options.executor(tx).unwrap();
    assert!(executor.index().is_empty(), "no system set yet: the list's first");
    let release = executor.release().unwrap();
    assert_eq!((release.name.as_str(), release.version.as_str()), ("Omarchy A", orchard_runtime::demo::RELEASE_VERSION));
    assert_eq!((release.account_user.as_deref(), release.account_pin, release.ready.is_some()), (Some("tablet"), true, true));
    let space = orchard_flow::Space::of(release.minimum_bytes, release.recommended_bytes);
    assert_eq!((space.minimum_gb(), space.recommended_gb()), (8, 16));
    assert!(release.install_tools.is_none(), "the tools' source is \"the chosen Orchard\": no URL of a build");
    // The 32-bit boards' release, and the one a board installed: the same facts.
    assert_eq!(executor.release_for("j71b").unwrap().name, "Omarchy A");
    assert_eq!(executor.resolved_kernel_package("j71b"), None);
    // The system chosen from the demo's list is the release's.
    let listed = orchard_runtime::demo::systems();
    let other = listed.iter().find(|d| d.system.id != "omarchy-a").expect("the demo lists several");
    executor.set_system(&other.repository, other.tags.as_deref(), other.system.pick(None));
    assert_eq!(executor.release().unwrap().name, other.system.name);
    // The whole demo driver starts under the seal, its system taken by name.
    struct Quiet;
    impl orchard_runtime::driver::Observer for Quiet {
        fn changed(&mut self, _flow: &orchard_flow::Flow) {}
    }
    let handle = orchard_runtime::driver::start_demo(options, Quiet).unwrap();
    assert_eq!(handle.executor.release().unwrap().name, "Omarchy A");
    let written: Vec<_> = walk(&cache);
    assert!(written.is_empty(), "nothing is cached: {written:?}");
    let _ = std::fs::remove_dir_all(&cache);

    // The files of this computer are read and written as ever.
    let dir = std::env::temp_dir().join(format!("orchard-sealed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = orchard_cache::store::Store::open(Some(&dir)).unwrap();
    std::fs::write(store.dir().join("note"), "kept").unwrap();
    assert_eq!(std::fs::read_to_string(store.dir().join("note")).unwrap(), "kept");
    // And the demo's own data.
    assert!(!orchard_runtime::demo::device().board.is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every file under `dir`.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.path() {
            path if path.is_dir() => found.extend(walk(&path)),
            path => found.push(path),
        }
    }
    found
}
