//! Host-only checks; no USB access.
use super::*;
use clap::Parser;

fn args(given: &[&str]) -> Args {
    match crate::args::Cli::try_parse_from([&["orchard", "run"], given].concat()).map(|cli| cli.command) {
        Ok(crate::args::Command::Run(args)) => args,
        _ => panic!("{given:?} does not parse"),
    }
}

fn parses(given: &[&str]) -> bool {
    crate::args::Cli::try_parse_from([&["orchard", "run"], given].concat()).is_ok()
}

#[test]
fn a_kernel_comes_with_its_device_tree_and_initramfs() {
    let linux = ["--kernel", "Image.gz", "--dtb", "a.dtb", "--dtb", "b.dtb", "--initramfs", "initramfs.cpio.gz"];
    let got = wanted(&args(&linux), None).unwrap().unwrap();
    assert_eq!(got.dtbs, [PathBuf::from("a.dtb"), PathBuf::from("b.dtb")]);
    for flag in ["--kernel", "--initramfs"] {
        let mut missing = linux.to_vec();
        let at = missing.iter().position(|arg| *arg == flag).unwrap();
        missing.drain(at..at + 2);
        assert!(wanted(&args(&missing), None).is_err(), "without {flag}");
    }
    assert!(wanted(&args(&["--kernel", "Image.gz", "--initramfs", "i"]), None).is_err());
}

#[test]
fn bare_starts_m1n1_alone_and_takes_no_linux() {
    assert_eq!(wanted(&args(&["--bare"]), None).unwrap(), None);
    assert_eq!(wanted(&args(&["--bare", "--ibss", "--m1n1", "m1n1.macho"]), None).unwrap(), None);
    for linux in [&["--kernel", "k"][..], &["--bootargs", "quiet"], &["--proxy"], &["--no-build"]] {
        assert!(!parses(&[&["--bare"], linux].concat()), "{linux:?}");
    }
}

#[test]
fn a_project_is_the_default_and_takes_the_builds_options() {
    assert_eq!(args(&[]).build.directory(), Path::new("."));
    let given = args(&["payload", "--device", "j71b", "--no-build", "--checkra1n"]);
    assert_eq!(given.build.directory(), Path::new("payload"));
    assert!(given.no_build);
}

#[test]
fn a_kernel_is_a_tree_to_build_or_an_image_to_boot() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, image) = (dir.path().join("linux"), dir.path().join("Image.gz"));
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(&image, b"").unwrap();
    let (tree, image) = (tree.to_str().unwrap(), image.to_str().unwrap());
    // A directory is the build's option: the project is built from it,
    // under the option's older name too.
    for flag in ["--kernel", "--kernel-tree"] {
        let given = args(&["payload", flag, tree]);
        assert_eq!(given.build.kernel_image(), None, "{flag}");
        assert_eq!(wanted(&given, None).unwrap(), None, "{flag}");
    }
    assert!(!parses(&["--kernel", tree, "--kernel-dir", "staged"]));
    // The build's file still names the kernel that is booted.
    let file: Shortcut = toml::from_str("kernel = \"/k/Image.gz\"\ndtb = [\"/k/a.dtb\"]\ninitramfs = \"i\"\n").unwrap();
    let got = wanted(&args(&["payload", "--kernel", tree]), Some((file, Path::new("/p/run.toml")))).unwrap().unwrap();
    assert_eq!(got.kernel, PathBuf::from("/k/Image.gz"));
    // A file is the kernel to boot, and needs what goes with it.
    let given = args(&["--kernel", image, "--dtb", "a.dtb", "--initramfs", "i"]);
    assert_eq!(given.build.kernel_image(), Some(Path::new(image)));
    assert_eq!(wanted(&given, None).unwrap().unwrap().kernel, PathBuf::from(image));
    assert!(wanted(&args(&["--kernel", image]), None).is_err());
}

#[test]
fn the_file_gives_what_the_options_leave_out() {
    let file = || -> Shortcut {
        toml::from_str("kernel = \"/k/Image.gz\"\ndtb = [\"/k/a.dtb\"]\ninitramfs = \"initramfs.cpio.gz\"\nbootargs = \"quiet\"\n").unwrap()
    };
    let at = Path::new("/p/out/apple-16k/run.toml");
    let got = wanted(&args(&["/p"]), Some((file(), at))).unwrap().unwrap();
    assert_eq!(got.kernel, PathBuf::from("/k/Image.gz"));
    // A relative path counts from the file.
    assert_eq!(got.initramfs, PathBuf::from("/p/out/apple-16k/initramfs.cpio.gz"));
    assert_eq!(got.bootargs.as_deref(), Some("quiet"));
    let got = wanted(&args(&["/p", "--bootargs", "debug", "--dtb", "mine.dtb"]), Some((file(), at))).unwrap().unwrap();
    assert_eq!(got.bootargs.as_deref(), Some("debug"));
    assert_eq!(got.dtbs, [PathBuf::from("mine.dtb")]);
    assert!(toml::from_str::<Shortcut>("kernle = \"x\"").is_err());
}

#[test]
fn the_boot_route_is_named_once() {
    assert!(parses(&["--boot", "checkra1n"]));
    assert!(parses(&["--palera1n"]));
    assert!(!parses(&["--ibss", "--palera1n"]));
    assert!(!parses(&["--ibss", "--boot", "ibss"]));
}

#[test]
fn a_missing_directory_and_a_directory_without_a_project_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert!(nothing_to_run(&dir.path().join("missing"), true).is_err());
    let empty = nothing_to_run(dir.path(), false).unwrap_err();
    assert!(empty.message.starts_with("nothing to run in "), "{}", empty.message);
    assert!(nothing_to_run(dir.path(), true).is_ok());
    std::fs::write(dir.path().join("init"), "").unwrap();
    assert!(nothing_to_run(dir.path(), false).is_ok());
}

#[test]
fn a_pongo_given_is_the_one_a_start_takes() {
    // Given
    let dir = tempfile::tempdir().unwrap();
    let pongo = dir.path().join("Pongo.bin");
    std::fs::write(&pongo, b"pongo").unwrap();

    // When
    let given = local_pongo(&args(&["--bare", "--pongo", pongo.to_str().unwrap()])).unwrap();
    let none = local_pongo(&args(&["--bare"])).unwrap();
    let missing = local_pongo(&args(&["--bare", "--pongo", dir.path().join("missing").to_str().unwrap()]));

    // Then
    assert_eq!(given, Some(pongo));
    assert_eq!(none, None);
    assert!(missing.is_err());
}

#[test]
fn only_the_pongo_routes_take_a_pongo() {
    // When
    let takes = ["palera1n", "checkra1n", "ibss"].map(through_pongo);

    // Then
    assert_eq!(takes, [true, true, false]);
}

fn dfu(ecid: &str, pwned: Option<&str>) -> Device {
    Device {
        approval_pending: false,
        mode: Mode::Dfu,
        system: None,
        location: "1-1".into(),
        address: 1,
        product: None,
        identity: orchard_usb::Identity { ecid: Some(ecid.into()), pwned: pwned.map(str::to_owned), ..Default::default() },
    }
}

/// A kDFU phone in DFU mode for the person's board is waited for while its
/// boot ROM is closed; in kDFU, opened, or opened by us it goes on.
#[test]
fn a_phone_in_dfu_mode_waits_for_the_board_only_while_closed() {
    let routes = |from_dfu| orchard_flow::Routes { kdfu: true, from_dfu, ..Default::default() };
    assert!(for_board(&routes(false), false));
    assert!(!for_board(&routes(false), true) && !for_board(&routes(true), false) && !for_board(&Default::default(), false));
    let at = |serial: &str| Device { identity: orchard_usb::Identity::parse(serial), ..dfu("0x1a2b", None) };
    assert!(closed(&at("CPID:8950 BDID:02 ECID:0011223344556677 SRTG:[iBoot-1145.3]")));
    assert!(!closed(&at("CPID:8950 BDID:02 ECID:0011223344556677 SRTG:[iBoot-1145.3] PWND:[checkm8]")));
    assert!(!closed(&at("CPID:8950 BDID:02 ECID:0011223344556677")));
}

#[test]
fn a_device_not_in_pwned_dfu_mode_needs_the_person_without_waiting() {
    let found = dfu("0x1a2b", None);
    let started = Instant::now();
    let err = wait_pwned(&found, Duration::ZERO, || Ok(vec![dfu("0x1a2b", None)])).unwrap_err();
    assert_eq!(err.code, Code::NeedsInput);
    assert_eq!(err.code.exit_status(), 5);
    assert!(started.elapsed() < Duration::from_millis(200));
}

#[test]
fn the_wait_ends_when_the_same_device_is_in_pwned_dfu_mode() {
    let found = dfu("0x1a2b", None);
    let mut calls = 0;
    let got = wait_pwned(&found, Duration::from_secs(5), || {
        calls += 1;
        Ok(match calls {
            1 => vec![dfu("1a2b", None), dfu("0x99", Some("usbliter8"))],
            _ => vec![dfu("0x99", Some("usbliter8")), dfu("1A2B", Some("usbliter8"))],
        })
    })
    .unwrap();
    assert_eq!(got.identity.pwned.as_deref(), Some("usbliter8"));
    assert_eq!(calls, 2);
}

#[test]
fn no_wait_parses() {
    assert!(args(&["--no-wait"]).no_wait);
    assert!(!args(&[]).no_wait);
}

#[test]
fn a_device_running_ios_is_taken_into_dfu_mode_first() {
    let device = |mode| Device { mode, system: None, location: "1".into(), address: 1, product: None, identity: Default::default(), approval_pending: false };
    // iOS (a jailbroken 32-bit board goes into kDFU from there) and recovery mode.
    assert!(elsewhere(&[device(Mode::Normal)]));
    assert!(elsewhere(&[device(Mode::Recovery)]));
    // Already in DFU mode, or nothing Orchard takes there: only waited for.
    assert!(!elsewhere(&[device(Mode::Dfu)]));
    assert!(!elsewhere(&[device(Mode::Linux)]), "a Linux that isn't ours");
    assert!(!elsewhere(&[]));
}

/// A board's peripheral firmware is kept by board and recipe: the same
/// recipe finds the same archive, another board or recipe another one.
#[test]
fn peripheral_firmware_is_kept_by_board_and_recipe() {
    let Ok(dir) = std::env::var("ORCHARD_TEST_DATA") else {
        eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
        return;
    };
    let catalog = Catalog::open(std::path::Path::new(&dir)).unwrap();
    let recipe = |name: &str| catalog.board(name).unwrap().recipe(Kind::Peripheral).unwrap();
    let (n71, j71b) = (recipe("n71"), recipe("j71b"));
    assert_eq!(firmware_origin("n71", &n71), firmware_origin("n71", &recipe("n71")));
    assert_ne!(firmware_origin("n71", &n71), firmware_origin("j71b", &j71b));
    assert_ne!(firmware_origin("n71", &n71), firmware_origin("n71b", &n71));
}
