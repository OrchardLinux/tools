//! A RAM boot: m1n1 on the device in DFU mode, alone or with a Linux it
//! starts at once, by the board's boot route.
//!
//! `orchard run --kernel Image.gz --dtb board.dtb --initramfs initramfs.cpio.gz`
//!
//! The kernel, device tree and initramfs go up in one upload behind m1n1
//! where they fit, and through m1n1's proxy where they are too large for
//! the route's upload or `--proxy` asks for it. Without a kernel, m1n1 is
//! started and left waiting on USB.
use crate::args::Global;
use crate::commands::build::{self, BuildArgs};
use crate::commands::install::BootFlags;
use crate::output::{self, Output, Report};
use orchard_boards::catalog::{Board, Catalog, Kind};
use orchard_boards::data::firmware::Inputs;
use orchard_boards::{pack, peripheral};
use orchard_cache::store::Store;
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::select::{Choice, Selector};
use orchard_device::session::Session;
use orchard_device::{deadline::Deadline, usb};
use orchard_formats::{cpio, fdt, m1n1};
use orchard_runtime::driver::Options;
use orchard_usb::{Device, Host, Mode};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The most a patched iBoot is sent behind m1n1 in one upload: one took
/// 42 MiB and refused 48 MiB on a j71b. More goes through m1n1's proxy.
const IBOOT_UPLOAD: usize = 40 << 20;

/// The file a build leaves for `run`, in a directory given to it.
const SHORTCUT: &str = "run.toml";

#[derive(clap::Args)]
#[command(mut_arg("kernel_tree", |arg| arg.value_name("PATH").help(KERNEL).long_help(KERNEL)))]
pub struct Args {
    /// The project to build and boot (the build's own options apply), or
    /// a run.toml or a directory with one: the options below, written down
    #[command(flatten)]
    build: BuildArgs,
    /// Boot what the project's last build left, without building
    #[arg(long, conflicts_with = "bare")]
    no_build: bool,
    /// Start m1n1 alone and leave it waiting on USB (a Galaxy: its loader,
    /// in fastboot)
    #[arg(long, conflicts_with_all = ["kernel_tree", "dtb", "initramfs", "bootargs", "firmware", "proxy"])]
    bare: bool,
    /// Experimental: start Apple's update ramdisk and restore kernel from
    /// the board's firmware by the ibss route, in place of m1n1. Nothing is
    /// restored: the ramdisk's restore daemon waits
    #[arg(long, hide = true, conflicts_with_all = ["bare", "no_build", "m1n1", "kernel_tree", "dtb", "initramfs", "bootargs", "firmware", "proxy"])]
    apple_ramdisk: bool,
    /// Experimental, with --apple-ramdisk: the program the ramdisk carries
    /// (ramdisk/out/orchard-ramdisk), asked for the storage layout and its
    /// checks once the ramdisk is up
    #[arg(long, hide = true, requires = "apple_ramdisk")]
    ramdisk_program: Option<PathBuf>,
    /// Experimental, with --ramdisk-program: a further signed program the
    /// ramdisk's trust cache lists, to put in later with orchard
    /// ramdisk-shell (repeat for several)
    #[arg(long, hide = true, requires = "ramdisk_program")]
    trust: Vec<PathBuf>,
    /// Experimental, with --apple-ramdisk: sign the boot with this IM4M,
    /// such as the device's own boot ticket from its Preboot volume
    #[arg(long, hide = true, requires = "apple_ramdisk")]
    im4m: Option<PathBuf>,
    /// Experimental, with --apple-ramdisk: take the ramdisk and kernel from
    /// this IPSW (URL) instead of the board's firmware
    #[arg(long, hide = true, requires = "apple_ramdisk")]
    ramdisk_ipsw: Option<String>,
    /// Experimental, with --apple-ramdisk by the palera1n or checkra1n
    /// route: the kernel patcher of Orchard's Pongo build (a Pongo module),
    /// which Pongo loads before it boots iOS's kernel with the ramdisk
    #[arg(long, hide = true, requires = "apple_ramdisk")]
    kpf: Option<PathBuf>,
    /// Experimental, with --kpf and --ramdisk-program: no Apple ramdisk.
    /// The program alone in a small image, as the first process on the
    /// installed iOS system volume; nothing is fetched
    #[arg(long, hide = true, requires_all = ["kpf", "ramdisk_program"], conflicts_with = "ramdisk_ipsw")]
    program_only: bool,
    /// A Linux device tree; repeat for a kernel of several boards (m1n1
    /// takes the board's)
    #[arg(long)]
    dtb: Vec<PathBuf>,
    /// RAM filesystem archive
    #[arg(long)]
    initramfs: Option<PathBuf>,
    /// Linux command line
    #[arg(long)]
    bootargs: Option<String>,
    /// Append the board's peripheral firmware to the initramfs
    #[arg(long)]
    firmware: bool,
    /// A local m1n1 instead of Orchard's published one: the plain build for
    /// the palera1n and checkra1n routes, the Mach-O build for ibss (the
    /// 32-bit one on a 32-bit board)
    #[arg(long)]
    m1n1: Option<PathBuf>,
    /// With --bare, on a Galaxy that starts by U-Boot: build U-Boot from this
    /// tree and put it on the phone in place of the one there
    #[arg(long = "u-boot", value_name = "DIR", requires = "bare")]
    uboot: Option<PathBuf>,
    /// Firmware key file for the ibss route, instead of the cache and the
    /// device (also ORCHARD_FIRMWARE_KEYS)
    #[arg(long)]
    keys: Option<PathBuf>,
    /// Upload the kernel through m1n1's proxy even where one upload would do
    #[arg(long)]
    proxy: bool,
    /// The boot route from DFU mode (ibss, palera1n, checkra1n);
    /// otherwise ORCHARD_BOOT, else the first that fits the device: ibss,
    /// the default wherever it works
    #[arg(long, value_name = "ROUTE")]
    boot: Option<String>,
    /// Don't take a device running iOS into kDFU: start it from DFU mode
    #[arg(long)]
    no_kloader: bool,
    /// Linux: run the exploit on one CPU core and keep the others busy until
    /// it is through, for computers where it only succeeds under load (also
    /// ORCHARD_BUSY_CPU=1)
    #[arg(long)]
    busy_cpu: bool,
    #[command(flatten)]
    short: BootFlags,
    /// End once the start has gone out, without waiting for m1n1 or Linux
    /// to show up on USB: for a system that never does. A device that has
    /// to be in pwned DFU mode first and is not ends the run at once (status 5)
    #[arg(long)]
    no_wait: bool,
    /// Seconds to wait for the device in DFU mode (or a Galaxy in download mode)
    #[arg(long, default_value = "0")]
    wait: u64,
    /// Approve putting lk2nd or U-Boot into a Galaxy's boot partition from Samsung's
    /// download mode without asking (Android no longer starts)
    #[arg(long)]
    yes: bool,
    /// Total seconds for device work, after the files have been prepared
    #[arg(long, default_value = "300", value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// What `--kernel` is to `run`: the build's option, and a kernel to boot.
const KERNEL: &str = "A directory: the kernel tree to build the project's kernel from, as it is. A file: a Linux kernel \
                      image to boot instead of a project, with --dtb and --initramfs; nothing is built or read from a file";

/// `run.toml`: `run`'s own options for a Linux, written down. Paths count
/// from the file's directory.
#[derive(Debug, Default, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Shortcut {
    kernel: Option<PathBuf>,
    #[serde(default)]
    dtb: Vec<PathBuf>,
    initramfs: Option<PathBuf>,
    bootargs: Option<String>,
    #[serde(default)]
    firmware: bool,
    /// An m1n1 built with this project.
    m1n1: Option<PathBuf>,
    /// Older builds' Project Cascadia loader, which no route starts any
    /// more: read, and left alone.
    #[allow(dead_code)]
    loader: Option<PathBuf>,
}

/// The Linux a run is to boot, where it boots one: what the options name,
/// and for what they leave out, what the file does.
#[derive(Debug, PartialEq)]
struct Wanted {
    kernel: PathBuf,
    dtbs: Vec<PathBuf>,
    initramfs: PathBuf,
    bootargs: Option<String>,
    firmware: bool,
}

fn wanted(args: &Args, file: Option<(Shortcut, &Path)>) -> Result<Option<Wanted>> {
    let (file, base) = file.map(|(file, path)| (file, path.parent().unwrap_or(Path::new(".")).to_owned())).unwrap_or_default();
    let from_file = |path: PathBuf| base.join(path);
    let kernel = args.build.kernel_image().map(Path::to_owned).or(file.kernel.map(from_file));
    let dtbs = match args.dtb.is_empty() {
        true => file.dtb.into_iter().map(from_file).collect(),
        false => args.dtb.clone(),
    };
    let initramfs = args.initramfs.clone().or(file.initramfs.map(from_file));
    let bootargs = args.bootargs.clone().or(file.bootargs);
    let firmware = args.firmware || file.firmware;
    let Some(kernel) = kernel else {
        return match !dtbs.is_empty() || initramfs.is_some() || bootargs.is_some() || firmware || args.proxy {
            true => Err(invalid("a device tree, an initramfs, boot arguments, --firmware and --proxy are for a kernel: give --kernel")),
            false => Ok(None),
        };
    };
    let Some(initramfs) = initramfs else {
        return Err(invalid("a kernel needs an initramfs: give --initramfs"));
    };
    if dtbs.is_empty() {
        return Err(invalid("a kernel needs the board's device tree: give --dtb"));
    }
    Ok(Some(Wanted { kernel, dtbs, initramfs, bootargs, firmware }))
}

/// The run.toml `source` stands for: the file itself, the one in the
/// directory, or the one a build for `platform` left in the project.
fn shortcut(source: &Path, platform: Option<&str>) -> Result<PathBuf> {
    if source.is_file() {
        return Ok(source.to_owned());
    }
    let direct = source.join(SHORTCUT);
    if direct.is_file() {
        return Ok(direct);
    }
    let built = platform.map(|platform| source.join("out").join(platform).join(SHORTCUT));
    match built {
        Some(built) if built.is_file() => Ok(built),
        Some(built) => Err(Error::new(Code::NotFound, format!("no build for this board in {}", source.display())).hint(format!("orchard build makes {}", built.display()))),
        None => Err(Error::new(Code::NotFound, format!("no {SHORTCUT} in {}", source.display()))),
    }
}

/// Refuses a directory that does not exist, and one that is no project when
/// the options name nothing to boot, before a device or a build is asked
/// for anything.
fn nothing_to_run(directory: &Path, explicit: bool) -> Result<()> {
    std::fs::metadata(directory).context(directory.display())?;
    let project = directory.is_file()
        || ["init", SHORTCUT, "orchard.toml", "out"].iter().any(|name| directory.join(name).exists());
    if explicit || project {
        return Ok(());
    }
    Err(Error::new(Code::NotFound, format!("nothing to run in {}: it has no init, {SHORTCUT} or orchard.toml", directory.display()))
        .hint("orchard run --bare starts the loader alone, orchard install NAME installs a distribution, and a project to run is a directory with an init (docs/run.md)"))
}

impl Args {
    /// The project named as one of orchard's examples, where it is one
    /// ([`BuildArgs::locate`]).
    pub fn locate(mut self, global: &Global) -> Result<Args> {
        self.build = self.build.locate(global, &|line| output::progress(global, line))?;
        Ok(self)
    }
}

pub fn run(global: &Global, args: &Args) -> Result<Output> {
    // The run log: what is said here and what the tools print, in one file.
    if orchard_cache::runlog::start("run", &super::run_title()).is_some() {
        orchard_runtime::session_log::computer();
        orchard_cache::runlog::capture_stderr(true);
    }
    let started = Instant::now();
    let say = |message: &str| output::progress(global, &format!("[{:.3}s] {message}", started.elapsed().as_secs_f64()));

    // What to boot: m1n1 alone, the files the options name, a run.toml, or
    // the project, built first. The board's platform names the file of a
    // build that is taken as it is.
    let directory = args.build.directory();
    if args.apple_ramdisk && args.build.kernel_image().is_some() {
        return Err(invalid("--apple-ramdisk starts Apple's restore kernel: it takes no kernel of your own"));
    }
    let explicit = args.bare || args.apple_ramdisk || args.build.kernel_image().is_some();
    // Read before the device is touched, with this run's token.
    let ramdisk_program = args.ramdisk_program.as_deref().map(read).transpose()?;
    let ramdisk_trusted = args.trust.iter().map(|path| read(path)).collect::<Result<Vec<_>>>()?;
    let ramdisk_token = orchard_runtime::overlay::Identity::random().token_hex();
    nothing_to_run(directory, explicit)?;
    if explicit {
        wanted(args, None)?;
    }
    // A distribution checkout's release: its installer system, from RAM.
    let release = match explicit || directory.is_file() {
        true => None,
        false => build::release(global, &args.build, !args.no_build)?,
    };
    if release.is_some() && (args.m1n1.is_some() || args.proxy || args.firmware || args.bootargs.is_some() || !args.dtb.is_empty() || args.initramfs.is_some()) {
        return Err(invalid("a distribution checkout's release is booted as it is built: --m1n1, --proxy, --firmware, --bootargs, --dtb and --initramfs are for a kernel of your own"));
    }
    let file_at = match () {
        _ if explicit || release.is_some() => None,
        _ if directory.is_file() => Some(directory.to_owned()),
        _ if directory.join(SHORTCUT).is_file() => Some(directory.join(SHORTCUT)),
        _ if args.no_build => None,
        _ => {
            say("Building");
            Some(build::payload(global, &args.build)?.join(SHORTCUT))
        }
    };
    let local_m1n1 = args.m1n1.as_deref().map(read).transpose()?;
    let local_pongo = local_pongo(args)?;

    let store = Store::open(global.cache.as_deref())?;
    let data = global.data_dir()?;
    let catalog = Catalog::open(&data)?;

    // A MediaTek board's firmware comes out of its maker's update; fetch it
    // into the cache before the boot ROM answers, which waits only seconds
    // for its host.
    if args.firmware {
        if let Some(name) = args.build.board()? {
            let board = catalog.board(&name)?;
            if let Some(update) = board.mediatek().ok().and_then(|m| m.firmware) {
                say("Preparing the board's peripheral firmware");
                let mut said = |line: &str| say(line);
                orchard_runtime::mediatek::firmware(&store, &update, &mut said)?;
            }
        }
    }

    // MediaTek's boot ROM in download mode: the mediatek-brom route, which
    // starts Linux with the board's own preloader, no DFU round.
    // A phone waiting in lk2nd's fastboot: the lk2nd route, from RAM. It is
    // there already when it is, so the boot ROM's wait is only for no phone.
    // With both on USB, the board --device names says which: a MediaTek
    // chip's boot ROM data, or the board's Android boot image data.
    // A Galaxy in Samsung's download mode gets lk2nd first (approved), and
    // one the named board says needs it is waited for there.
    let named = args.build.board().ok().flatten();
    let wait = Duration::from_secs(args.wait);
    let phone = match &args.uboot {
        Some(tree) => Some(super::samsung::replace_uboot(global, &catalog, &store, named.as_deref(), tree, args.yes, wait, &say)?),
        None => super::samsung::fastboot_or_put(global, &catalog, &store, named.as_deref(), args.yes, wait, &say)?,
    };
    // The loader alone: it waits in fastboot, and says which phone it is on.
    if let (true, Some(phone)) = (args.bare, &phone) {
        let unit = orchard_runtime::lk2nd::unit(phone).ok_or_else(|| Error::new(Code::Unsupported, "the phone in fastboot doesn't say what it is"))?;
        let board = catalog.board_reported(&unit.compatible)?;
        return Ok(Booted {
            reached: "The loader is waiting in fastboot",
            board: board.name,
            location: phone.location.clone(),
            route: unit.loader.route().to_owned(),
            through_proxy: false,
            total_seconds: started.elapsed().as_secs_f64(),
            device_seconds: 0.0,
        }
        .into());
    }
    let rom = match phone {
        Some(_) => mediatek_rom_now(global)?,
        None => mediatek_rom_within(global, Duration::from_secs(args.wait))?,
    };
    let route = match (&rom, &phone) {
        (Some(_), Some(_)) => match args
            .build
            .board()?
            .map(|name| catalog.board(&name))
            .transpose()?
        {
            Some(board) if catalog.board_chip(&board)?.brom.is_some() => Some("mediatek-brom"),
            Some(board) if orchard_runtime::lk2nd::samsung_loader(&catalog, &board).is_some() || board.android_boot().is_ok() => phone_route(&phone),
            _ => {
                return Err(Error::new(
                    Code::Ambiguous,
                    "a device in MediaTek's download mode and a phone in fastboot are both connected",
                )
                .hint(orchard_device::select::NAME_ONE))
            }
        },
        (Some(_), None) => Some("mediatek-brom"),
        (None, Some(_)) => phone_route(&phone),
        (None, None) => None,
    };
    match route {
        Some(route @ ("lk2nd" | "u-boot")) => {
            let phone = phone.expect("a phone");
            return run_zimage(
                args, &catalog, &store, phone, route, file_at, started, &say,
            );
        }
        Some(_) => {
            let rom = rom.expect("a boot ROM");
            return run_zimage(
                args,
                &catalog,
                &store,
                rom,
                "mediatek-brom",
                file_at,
                started,
                &say,
            );
        }
        None => {}
    }

    // A device waiting in m1n1's proxy already: what is to boot goes
    // through it, with no DFU round. Not where m1n1 itself is what is to
    // start (--bare, --m1n1) or Apple's ramdisk.
    let parked = match args.bare || args.apple_ramdisk || args.m1n1.is_some() {
        true => None,
        false => parked(global),
    };
    let (mut session, original, device) = match &parked {
        Some(found) => {
            let (session, device) = parked_session(&catalog, found)?;
            let original = session.device().clone();
            (session, original, device)
        }
        None => {
            let (session, original, device) = from_dfu(global, args, &catalog, &say)?;
            (session, original, device)
        }
    };
    let board = catalog.board(&device.board)?;
    match parked {
        Some(_) => say(&format!("{} at {}, waiting in m1n1: it starts from there", device.name, original.location)),
        None => say(&format!("{} at {}", device.name, original.location)),
    }

    // The runtime's routes, as install and launch take them.
    let (events, log) = std::sync::mpsc::channel();
    let mut options = Options::new(orchard_flow::App::Launcher);
    options.data = Some(data.clone());
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    options.boot = args.boot.clone().or(args.short.route().map(str::to_owned));
    if args.busy_cpu {
        orchard_runtime::flags::set_busy_cpu();
    }
    options.index = release.as_ref().map(|index| format!("file://{}", index.display()));
    options.pongo = local_pongo.clone();
    let executor = options.executor(events)?;
    executor.check_boot()?;
    let route = executor.boot_route(&device.board)?;
    // How the start is made: the route from DFU mode, or the m1n1 running.
    let how = match parked {
        Some(_) => "through the m1n1 running on it".to_owned(),
        None => format!("by the {} route", route.name),
    };
    let route_name = match parked {
        Some(_) => "m1n1".to_owned(),
        None => route.name.clone(),
    };
    if parked.is_some() && local_pongo.is_some() {
        return Err(invalid("the device runs m1n1 already: --pongo is for a start from DFU mode"));
    }
    if explicit && local_pongo.is_some() && !through_pongo(&route.name) {
        return Err(invalid(&format!("the {} route does not go through Pongo: --pongo is for the palera1n and checkra1n routes", route.name)));
    }
    if release.is_some() {
        let name = executor.release()?.name;
        say(&format!("Starting {name}'s installer system {how}; nothing is installed"));
        let deadline = Deadline::after(Duration::from_secs(args.timeout));
        let device_started = Instant::now();
        orchard_runtime::chain::boot_install_env_in(&executor, &mut session, &device)?;
        drop(executor);
        drop(log);
        let reached = match args.no_wait {
            true => "The start has gone out; not waited for",
            false => {
                say("Waiting for the installer system");
                session.wait_for(Mode::Linux, deadline.left()?)?;
                "The release's installer system is running in RAM; nothing is installed"
            }
        };
        drop(session);
        return Ok(Booted {
            reached,
            board: board.name,
            location: original.location,
            route: route_name.clone(),
            through_proxy: false,
            total_seconds: started.elapsed().as_secs_f64(),
            device_seconds: device_started.elapsed().as_secs_f64(),
        }
        .into());
    }
    if route.ends.as_deref() != Some("m1n1") {
        return Err(Error::new(Code::Unsupported, format!("run starts m1n1; the {} route ends elsewhere", route.name)));
    }
    let file_at = match file_at {
        None if !explicit && release.is_none() => Some(shortcut(directory, board.platform.as_deref())?),
        at => at,
    };
    let file = match file_at {
        Some(path) => {
            let text = std::fs::read_to_string(&path).context(path.display())?;
            let file: Shortcut = toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned())).context(path.display())?;
            Some((file, path))
        }
        None => None,
    };
    let built_m1n1 = file.as_ref().and_then(|(file, path)| {
        Some(path.parent()?.join(file.m1n1.as_ref()?))
    });
    let local_m1n1 = match local_m1n1 {
        Some(loader) => Some(loader),
        None => built_m1n1.as_deref().map(read).transpose()?,
    };
    let ibss = route.name == "ibss";
    // Read before the device is touched.
    let kpf = args.kpf.as_deref().map(read).transpose()?;
    if args.apple_ramdisk {
        match (ibss, through_pongo(&route.name), &kpf) {
            (true, _, None) | (false, true, Some(_)) => {}
            (true, _, Some(_)) => return Err(invalid("--kpf is for the routes through Pongo: the ibss route starts Apple's restore kernel")),
            (false, true, None) => return Err(invalid(&format!("by the {} route Pongo boots iOS's kernel with Apple's ramdisk: give its kernel patcher with --kpf FILE", route.name))),
            (false, false, _) => return Err(invalid(&format!("Apple's ramdisk is started by the ibss, palera1n and checkra1n routes, not the {} route", route.name))),
        }
        if !ibss && args.im4m.is_some() {
            return Err(invalid("--im4m signs the ibss route's boot: Pongo boots without a manifest"));
        }
    }
    // The 32-bit chips take a 32-bit m1n1 and a zImage.
    let arm = catalog.board_chip(&board)?.architecture == "arm";
    if let Some(m1n1) = &local_m1n1 {
        let fits = match (ibss, arm) {
            (true, true) => m1n1::is_macho_arm(m1n1),
            (true, false) => m1n1::is_macho(m1n1),
            (false, _) => !m1n1::is_macho(m1n1) && !m1n1::is_macho_arm(m1n1),
        };
        if !fits {
            return Err(invalid(match (ibss, arm) {
                (true, true) => "this board takes m1n1's 32-bit Mach-O build (m1n1-armv7.macho)",
                (true, false) => "the ibss route takes m1n1's Mach-O build (m1n1-idevice.macho)",
                (false, _) => "this route takes m1n1's plain build (m1n1.bin)",
            }));
        }
    }

    // The Linux to boot: the options, and the build's file where one is named.
    let wanted = match file {
        Some((file, path)) => wanted(args, Some((file, &path)))?,
        None => wanted(args, None)?,
    };
    let kernel = wanted.as_ref().map(|w| read(&w.kernel)).transpose()?;
    let dtbs = wanted.as_ref().map_or(Ok(Vec::new()), |w| w.dtbs.iter().map(|path| read(path)).collect::<Result<Vec<_>>>())?;
    let mut initramfs = wanted.as_ref().map(|w| read(&w.initramfs)).transpose()?.unwrap_or_default();
    let bootargs = wanted.as_ref().and_then(|w| w.bootargs.clone());
    for dtb in &dtbs {
        fdt::Tree::read(dtb)?;
    }
    let compressed = kernel.as_ref().is_some_and(|k| k.starts_with(&[0x1f, 0x8b]));
    let right_kernel = |k: &Vec<u8>| match arm {
        true => k.get(0x24..0x28) == Some(&0x016f_2818u32.to_le_bytes()[..]),
        false => compressed || k.get(56..60) == Some(b"ARM\x64".as_slice()),
    };
    if kernel.as_ref().is_some_and(|k| !right_kernel(k)) {
        return Err(invalid(match arm {
            true => "the kernel must be a 32-bit ARM zImage for this board",
            false => "kernel must be an ARM64 Image or gzip-compressed Image",
        }));
    }
    if arm && args.proxy {
        return Err(Error::new(Code::Unsupported, "the kernel goes behind m1n1 on the 32-bit boards; --proxy is not for them yet"));
    }
    if bootargs.as_deref().is_some_and(|s| s.contains('\0')) {
        return Err(invalid("boot arguments contain a NUL byte"));
    }
    // Through the proxy m1n1 is given one tree: the board's, by its name.
    let own_dtb = || -> Result<&Vec<u8>> {
        let named = wanted.as_ref().and_then(|w| w.dtbs.iter().position(|path| path.file_stem().and_then(|s| s.to_str()) == board.dtb.as_deref()));
        match (named, dtbs.as_slice()) {
            (Some(at), _) => Ok(&dtbs[at]),
            (None, [only]) => Ok(only),
            _ => Err(invalid("none of the device trees is named as the board's; give its --dtb alone")),
        }
    };

    // Optionally append board firmware as a second initramfs archive.
    if wanted.as_ref().is_some_and(|w| w.firmware) {
        match board.mediatek().ok().and_then(|m| m.firmware) {
            Some(update) => append_mediatek_firmware(&store, &update, &mut initramfs, &say)?,
            None => append_firmware(&store, &board, &mut initramfs, &say)?,
        }
    }

    // What m1n1 is to boot goes behind it where the route's upload takes
    // that much, else through its proxy once it runs.
    let linux = kernel.as_ref();
    let size = linux.map_or(0, |kernel| kernel.len() + dtbs.iter().map(Vec::len).sum::<usize>() + initramfs.len());
    // What a 32-bit iBEC takes in one upload has not been measured.
    // A device waiting in m1n1 takes everything through its proxy.
    let through_proxy = linux.is_some() && (args.proxy || parked.is_some() || (ibss && !arm && size > IBOOT_UPLOAD));
    let image = |m1n1: &[u8]| -> Result<Vec<u8>> {
        let m1n1 = local_m1n1.as_deref().unwrap_or(m1n1);
        match linux {
            Some(kernel) if !through_proxy => {
                let dtbs: Vec<&[u8]> = dtbs.iter().map(Vec::as_slice).collect();
                let linux = pack::Linux { kernel, dtbs: &dtbs, initramfs: Some(&initramfs), bootargs: bootargs.as_deref(), logo: None };
                pack::m1n1(m1n1, Some(&linux))
            }
            _ => Ok(m1n1.to_vec()),
        }
    };

    let deadline = Deadline::after(Duration::from_secs(args.timeout));
    if args.apple_ramdisk {
        say(&format!("Starting Apple's update ramdisk by the {} route; nothing is restored", route.name));
        let device_started = Instant::now();
        let program = ramdisk_program.as_deref().map(|binary| orchard_boards::ramdisk::Program { binary, token: &ramdisk_token, trusted: &ramdisk_trusted, whole: None });
        // orchard ramdisk-shell finds this boot's token there, and orchard
        // resize --ramdisk under the device's own name: it can then use the
        // ramdisk this run started.
        if ramdisk_program.is_some() {
            std::fs::write(super::ramdisk_shell::token_file(&store), &ramdisk_token)?;
            if let Some(ecid) = original.identity.ecid.as_deref() {
                orchard_runtime::ramdisk_access::save_token(executor.cache(), ecid, &ramdisk_token)?;
            }
        }
        match &kpf {
            Some(kpf) => {
                let ramdisk = match (args.program_only, program.as_ref()) {
                    (true, Some(program)) => orchard_runtime::chain::Ramdisk::Program(program),
                    _ => orchard_runtime::chain::Ramdisk::Apple(program.as_ref(), args.ramdisk_ipsw.as_deref()),
                };
                orchard_runtime::chain::start_ramdisk(&executor, &mut session, &device.board, kpf, ramdisk)?
            }
            None => orchard_runtime::ibss::start_ramdisk(&executor, &mut session, &device.board, args.keys.as_deref(), program.as_ref(), args.im4m.as_deref(), args.ramdisk_ipsw.as_deref())?,
        }
        drop(executor);
        drop(log);
        // Apple's restore mode shows up on USB as iOS does; which service
        // answers on the lockdown port tells the ramdisk from iOS booted
        // from storage.
        let reached = match args.no_wait {
            true => "The start has gone out; not waited for",
            false => {
                say("Waiting for Apple's restore kernel on USB");
                session.wait_for(Mode::Normal, deadline.left()?)?;
                say("Asking which system answers");
                let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
                let mut answer = Err(Error::new(Code::NoDevice, "usbmuxd doesn't see the device"));
                while deadline.left().is_ok() {
                    answer = orchard_runtime::usbmux::devices(socket).and_then(|devices| match devices.iter().filter(|d| d.usb).collect::<Vec<_>>().as_slice() {
                        [device] => orchard_runtime::lockdown::query_type(socket, &device.udid),
                        _ => Err(Error::new(Code::Ambiguous, "usbmuxd sees no or several devices on USB")),
                    });
                    if answer.is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                let kind = answer?;
                if kind == "com.apple.mobile.restored" && ramdisk_program.is_some() {
                    ask_ramdisk_program(socket, &ramdisk_token, &deadline, &say)?;
                }
                match kind.as_str() {
                    "com.apple.mobile.restored" => "Apple's restore ramdisk is up (restore mode)",
                    "com.apple.mobile.lockdown" => "iOS from the device's storage came up, not the ramdisk",
                    _ => "Something other than iOS or its restore ramdisk answers",
                }
            }
        };
        drop(session);
        return Ok(Booted {
            reached,
            board: board.name,
            location: original.location,
            route: route_name.clone(),
            through_proxy: false,
            total_seconds: started.elapsed().as_secs_f64(),
            device_seconds: device_started.elapsed().as_secs_f64(),
        }
        .into());
    }
    let device_started = Instant::now();
    if parked.is_some() {
        if built_m1n1.is_some() {
            say("The m1n1 built with the project isn't started: the device runs m1n1 already");
        }
    } else {
        say(&format!("Starting m1n1 by the {} route", route.name));
        if ibss {
            orchard_runtime::ibss::start(&executor, &mut session, &device.board, args.keys.as_deref(), image)?;
        } else {
            let published = match &local_m1n1 {
                Some(_) => Vec::new(),
                None => std::fs::read(executor.download(&executor.orchard_tools()?.m1n1)?)?,
            };
            orchard_runtime::chain::start_image(&executor, &mut session, &device.board, &image(&published)?)?;
        }
    }
    drop(executor);
    drop(log);

    let reached = match (linux, through_proxy) {
        // Through the proxy the start is only out once m1n1 has been talked to.
        (None, _) | (Some(_), false) if args.no_wait => "The start has gone out; not waited for",
        (None, _) => {
            say("Waiting for m1n1");
            session.wait_for(Mode::M1n1, deadline.left()?)?;
            "m1n1 is waiting on USB"
        }
        (Some(_), false) => {
            say("Waiting for Linux");
            session.wait_for(Mode::Linux, deadline.left()?)?;
            "Linux is running in RAM"
        }
        (Some(kernel), true) => {
            orchard_runtime::proxy_linux::start(&mut session, &deadline, &say, kernel, compressed, own_dtb()?, &initramfs, bootargs.as_deref())?;
            match args.no_wait {
                true => "The start has gone out; not waited for",
                false => {
                    say("Waiting for Linux");
                    session.wait_for(Mode::Linux, deadline.left()?)?;
                    "Linux is running in RAM"
                }
            }
        }
    };
    drop(session);
    Ok(Booted {
        reached,
        board: board.name,
        location: original.location,
        route: route_name.clone(),
        through_proxy,
        total_seconds: started.elapsed().as_secs_f64(),
        device_seconds: device_started.elapsed().as_secs_f64(),
    }
    .into())
}

/// Asks the program in Apple's restore ramdisk, through usbmux, for the
/// storage layout and its checks (the companion protocol's snapshot, which
/// the first time starts the Secure Enclave and mounts every volume
/// read-only), and prints that and its log.
fn ask_ramdisk_program(socket: &Path, token: &str, deadline: &Deadline, say: &dyn Fn(&str)) -> Result<()> {
    say("Connecting to the program in the ramdisk");
    let udid = orchard_runtime::usbmux::devices(socket)?
        .into_iter()
        .find(|d| d.usb)
        .ok_or_else(|| Error::new(Code::NoDevice, "usbmuxd doesn't see the device on USB"))?
        .udid;
    let port = orchard_boards::ramdisk::PROBE_PORT;
    let (mut client, hello) = loop {
        match orchard_runtime::companion::Client::connect_port(socket, &udid, port, token) {
            Ok(connected) => break connected,
            Err(e) if deadline.left().is_ok() => {
                say(&format!("Not yet: {}", e.message));
                std::thread::sleep(Duration::from_secs(2));
            }
            Err(e) => return Err(e),
        }
    };
    say(&format!("The program answers: {} (ECID {})", hello.machine, hello.ecid.as_deref().unwrap_or("unknown")));
    client.answer_within(Duration::from_secs(300))?;
    say("Asking for the storage layout (starts the Secure Enclave and mounts the volumes read-only)");
    let snapshot = client.snapshot_raw();
    let log = client.log();
    match &log {
        Ok(text) => eprintln!("--- the program's log ---\n{text}--- end of log ---"),
        Err(e) => say(&format!("No log: {}", e.message)),
    }
    let snapshot = snapshot?;
    eprintln!("{}", serde_json::to_string_pretty(&snapshot).unwrap_or_default());
    Ok(())
}

// Helpers below do file/byte work or one bounded device observation.

/// The one device in DFU mode that --ecid and --location leave, waited for
/// up to `wait`.
/// A device on USB that isn't in DFU mode yet is guided there first, in the
/// steps of `orchard dfu enter` (JSON and scripts keep waiting), under the
/// command's own name `title`: with several connected the person picks one,
/// iOS goes into recovery mode, then the button steps; a jailbroken 32-bit
/// board whose data enters by `kdfu` goes into kDFU from its own iOS
/// (kloader), unless `kloader` is off. Returns the device flags for what
/// comes after: the device that was guided, and no other.
///
/// A 32-bit phone that went into DFU mode for the person's board is waited
/// for until that has opened it, up to `board` (`say` says so).
pub(crate) fn guide_first(global: &Global, title: &str, wait: u64, kloader: bool, board: Duration, say: &dyn Fn(&str)) -> Result<Global> {
    let mut global = global.clone();
    if global.json || !std::io::IsTerminal::is_terminal(&std::io::stdout()) || !find(&global, Duration::ZERO).is_err_and(|e| e.code == Code::NoDevice) {
        return Ok(global);
    }
    if !elsewhere(&orchard_usb::list().map_err(usb::error)?) {
        return Ok(global);
    }
    // The steps draw on the terminal itself: what this command copies into
    // the run log is given back to it meanwhile.
    let logged = orchard_cache::runlog::path().is_some();
    orchard_cache::runlog::release_stderr();
    if !super::term::interactive() {
        if logged {
            orchard_cache::runlog::capture_stderr(true);
        }
        return match super::install::guide_to_dfu(&global, wait, kloader).0 {
            true => Ok(global),
            false => Err(Error::new(Code::NoDevice, "the device did not reach DFU mode")),
        };
    }
    // SAFETY: the steps catch Ctrl-C themselves; what it did before is put
    // back for the rest of the command.
    let interrupt = unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    let (ended, flow) = {
        let ui = super::prompts::Ui::start(title, false);
        let (ended, flow) = super::flow_loop::into_dfu(&ui, &global, wait, kloader, false);
        if let super::flow_loop::Ended::Failed(error) = &ended {
            ui.failed(error);
        }
        (ended, flow)
    };
    unsafe { libc::signal(libc::SIGINT, interrupt) };
    orchard_cache::runlog::release_stderr();
    if !matches!(ended, super::flow_loop::Ended::Done) {
        // How it ended stands on the terminal already.
        output::already_said(ended.status());
        return Err(Error::new(Code::NoDevice, "the device did not reach DFU mode"));
    }
    orchard_cache::runlog::capture_stderr(true);
    if let Some(ecid) = flow.state.device().and_then(|device| guided(&device.id.0)) {
        global.device.ecid = Some(ecid);
    }
    if flow.state.device().is_some_and(|device| for_board(&device.routes, flow.options.kloader)) {
        let found = find(&global, Duration::from_secs(30))?;
        if closed(&found) {
            say("Waiting for the device in pwned DFU mode");
            wait_pwned(&found, board, || orchard_usb::list().map_err(usb::error))?;
        }
    }
    Ok(global)
}

/// Whether a device guided into DFU mode goes there for the person's board:
/// kDFU was not chosen, and no tool of ours opens it.
fn for_board(routes: &orchard_flow::Routes, kloader: bool) -> bool {
    routes.kdfu && !routes.from_dfu && !kloader
}

/// Whether `device`, in DFU mode, is a boot ROM nothing has opened: it names
/// its version (`SRTG`), which an iBSS in kDFU doesn't, and has no mark.
fn closed(device: &Device) -> bool {
    device.identity.iboot.is_some() && device.identity.pwned.is_none()
}

/// The ECID a flow knows a device by, as the device flags take it. None
/// where it has none ("board-n94", "udid-...").
fn guided(id: &str) -> Option<String> {
    u64::from_str_radix(id, 16).ok().map(|_| id.to_owned())
}

/// Whether a device on USB runs something Orchard takes into DFU mode from:
/// iOS, recovery mode, or a system of ours.
fn elsewhere(devices: &[Device]) -> bool {
    devices.iter().any(|d| matches!(d.mode, Mode::Normal | Mode::Recovery) || (d.mode == Mode::Linux && d.system.is_some()))
}

/// Append the board's peripheral firmware from its maker's update
/// (`mediatek.toml`) to INITRAMFS as a second cpio archive.
fn append_mediatek_firmware(
    store: &Store,
    update: &orchard_boards::catalog::UpdateFirmware,
    initramfs: &mut Vec<u8>,
    say: &dyn Fn(&str),
) -> Result<()> {
    say("Preparing the board's peripheral firmware");
    let mut said = |line: &str| say(line);
    let files = orchard_runtime::mediatek::firmware(store, update, &mut said)?;
    let files: Vec<_> = files.iter().map(|(path, data)| cpio::File { path, data }).collect();
    initramfs.resize(initramfs.len().next_multiple_of(4), 0);
    initramfs.extend_from_slice(&cpio::write(&files)?);
    Ok(())
}

/// Append the board's peripheral firmware (its firmware recipe: from
/// Apple's restore image or Samsung's firmware server) to INITRAMFS as a
/// second cpio archive. The archive is made once per recipe and kept in the
/// cache by what it was made from; the temporary directory goes as soon as
/// its files are packed.
fn append_firmware(
    store: &Store,
    board: &Board,
    initramfs: &mut Vec<u8>,
    say: &dyn Fn(&str),
) -> Result<()> {
    say("Preparing the board's peripheral firmware");
    let recipe = board.recipe(Kind::Peripheral)?;
    let plan = peripheral::Plan::new(&recipe)?;
    if !plan.unsupported.is_empty() {
        let missing = plan
            .unsupported
            .iter()
            .map(|(destination, step)| format!("{step} ({destination})"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::new(
            Code::Unsupported,
            format!("unsupported peripheral firmware steps: {missing}"),
        ));
    }
    for destination in &plan.pending {
        say(&format!(
            "Firmware recipe marks {destination} as pending; skipping it"
        ));
    }
    // Made once per recipe: the archive of its files is kept in the
    // cache by what it was made from, and taken as it is next time.
    let made = firmware_origin(&board.name, &recipe);
    let layer = match store.get(&made)? {
        Some(layer) => layer,
        None => {
            let temporary = tempfile::tempdir()?;
            let written =
                plan.build(&mut Inputs::new(store, board, &recipe), temporary.path())?;
            let files = written
                .iter()
                .map(|file| {
                    Ok((
                        file.destination.as_str(),
                        read(&temporary.path().join(&file.destination))?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            let files: Vec<_> = files
                .iter()
                .map(|(path, data)| cpio::File { path, data })
                .collect();
            // Compressed: iBoot refuses a payload that grew too large.
            let mut layer = Vec::new();
            {
                let mut encoder = flate2::write::GzEncoder::new(&mut layer, flate2::Compression::default());
                std::io::Write::write_all(&mut encoder, &cpio::write(&files)?)?;
                encoder.finish()?;
            }
            store.put(&made, &layer)?;
            layer
        }
    };
    initramfs.resize(initramfs.len().next_multiple_of(4), 0);
    initramfs.extend_from_slice(&layer);
    Ok(())
}

/// The cache key of a board's peripheral firmware as `run` appends it: the
/// board and everything the recipe says (its firmware, inputs with their
/// hashes, outputs and steps). FORMAT changes when the way the files are
/// made does.
fn firmware_origin(board: &str, recipe: &orchard_boards::catalog::Recipe) -> orchard_cache::store::Key {
    const FORMAT: u32 = 3;
    let recipe = orchard_build::json::sha256(format!("{recipe:?}").as_bytes());
    orchard_cache::store::Key::Origin(format!("peripheral firmware {FORMAT}, board {board}, recipe {recipe}"))
}

/// The one device in DFU mode, and the board its chip and board numbers
/// name. A session follows it from here on, at its port, with its lock.
fn from_dfu(global: &Global, args: &Args, catalog: &Catalog, say: &dyn Fn(&str)) -> Result<(Session<Host>, Device, orchard_flow::Device)> {
    let most = if args.no_wait { Duration::ZERO } else { orchard_runtime::flags::pwned_dfu_wait() };
    let global = &guide_first(global, "orchard run", args.wait, !args.no_kloader, most, say)?;
    let found = find(global, Duration::from_secs(args.wait))?;
    // Where a board enters the boot ROM, the person brings the device into
    // pwned DFU mode; run waits for that, as install and launch do.
    let found = match board_enters(catalog, &found) {
        true => {
            match global.json {
                true => {
                    let _ = writeln!(std::io::stdout(), "{}", serde_json::json!({"event": "needs", "action": "pwned-dfu"}));
                }
                false => say("Waiting for the device in pwned DFU mode"),
            }
            wait_pwned(&found, most, || orchard_usb::list().map_err(usb::error))?
        }
        false => found,
    };
    let selector = Selector { ecid: found.identity.ecid.clone(), location: Some(found.location.clone()), mode: Some(Mode::Dfu), ..Default::default() };
    let session = Session::start(Host, &selector, None)?;
    let original = session.device().clone();
    let seen = orchard_runtime::identify(catalog, &original)
        .filter(|seen| !seen.device.board.is_empty())
        .ok_or_else(|| Error::new(Code::Unsupported, "the device in DFU mode is no board the data knows"))?;
    Ok((session, original, seen.device))
}

/// The one phone waiting in lk2nd's fastboot (of those the device flags
/// leave; the person's choice of several), if there is one. Fastboot names
/// no board unasked: the board flag is checked against what lk2nd reports.
pub(crate) fn fastboot_phone(global: &Global) -> Result<Option<Device>> {
    let devices = orchard_usb::list().map_err(usb::error)?;
    let selector = Selector { board: None, ..global.selector(None) };
    let phones: Vec<&Device> = devices.iter().filter(|d| d.mode == Mode::Fastboot && selector.matches(d)).collect();
    match selector.choose(&phones)? {
        Choice::One(i) => Ok(Some(phones[i].clone())),
        Choice::Nothing => Ok(None),
        Choice::Several(n) => Err(Error::new(Code::Ambiguous, format!("{n} phones are in fastboot")).hint(orchard_device::select::NAME_ONE)),
    }
}

/// As [`mediatek_rom_now`], waiting up to `wait` while no device of either kind
/// is there yet: a MediaTek boot ROM that gets no handshake soon gives up
/// download mode, so it is taken the moment it shows up. An Apple device in
/// DFU mode or m1n1 ends the wait (None: the Apple routes take it).
pub(crate) fn mediatek_rom_within(global: &Global, wait: Duration) -> Result<Option<Device>> {
    let until = Instant::now() + wait;
    loop {
        if let Some(rom) = mediatek_rom_now(global)? {
            return Ok(Some(rom));
        }
        let selector = global.selector(None);
        let apple = orchard_usb::list().map_err(usb::error)?.into_iter().any(|d| matches!(d.mode, Mode::Dfu | Mode::M1n1) && selector.matches(&d));
        if apple || Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The one device in MediaTek's boot ROM download mode, or waiting in its
/// preloader (of those the device flags leave; the person's choice of
/// several), if there is one.
fn mediatek_rom_now(global: &Global) -> Result<Option<Device>> {
    let devices = orchard_usb::list().map_err(usb::error)?;
    let selector = global.selector(None);
    let roms: Vec<&Device> = devices.iter().filter(|d| matches!(d.mode, Mode::Brom | Mode::Preloader) && selector.matches(d)).collect();
    match selector.choose(&roms)? {
        Choice::One(i) => Ok(Some(roms[i].clone())),
        Choice::Nothing => Ok(None),
        Choice::Several(n) => Err(Error::new(Code::Ambiguous, format!("{n} devices are in MediaTek's download mode")).hint(orchard_device::select::NAME_ONE)),
    }
}

/// `orchard run` by the mediatek-brom route: the board named with
/// --device (its boot ROM does not tell boards with one chip apart), its
/// preloader from the maker's update file, then the kernel, its device
/// tree and the initramfs.
#[allow(clippy::too_many_arguments)]
fn run_zimage(args: &Args, catalog: &Catalog, store: &Store, rom: Device, route: &str, file_at: Option<PathBuf>, started: Instant, say: &dyn Fn(&str)) -> Result<Output> {
    let board = match route {
        "lk2nd" | "u-boot" => {
            let unit = orchard_runtime::lk2nd::unit(&rom).ok_or_else(|| Error::new(Code::Unsupported, "the phone in fastboot answers neither as lk2nd nor as U-Boot on a phone orchard knows"))?;
            let loader = unit.loader.name();
            let found = catalog.board_reported(&unit.compatible)?;
            if let Some(named) = args.build.board()? {
                if named != found.name {
                    return Err(invalid(&format!(
                        "{loader} reports {}, not {named}",
                        found.name
                    )));
                }
            }
            say(&format!("{} at {}, in {loader}'s fastboot", found.display_name, rom.location));
            found
        }
        _ => {
            let name = args.build.board()?.ok_or_else(|| invalid("a MediaTek boot ROM doesn't tell which board it is on: name it with --device BOARD"))?;
            let board = catalog.board(&name)?;
            if catalog.board_chip(&board)?.brom.is_none() {
                return Err(Error::new(Code::Unsupported, format!("{} is no MediaTek board the mediatek-brom route knows", board.name)));
            }
            say(&format!("{} at {}, {}", board.display_name, rom.location, match rom.mode { Mode::Preloader => "waiting in its preloader", _ => "in MediaTek's boot ROM" }));
            board
        }
    };
    if args.bare || args.apple_ramdisk || args.m1n1.is_some() || args.proxy {
        return Err(invalid(&format!("the {route} route starts a kernel: --bare, --apple-ramdisk, --m1n1 and --proxy are for Apple's routes")));
    }
    let file = match file_at {
        Some(path) => {
            let text = std::fs::read_to_string(&path).context(path.display())?;
            let file: Shortcut = toml::from_str(&text).map_err(|e| Error::new(Code::Format, e.message().to_owned())).context(path.display())?;
            Some((file, path))
        }
        None => None,
    };
    let wanted = match file {
        Some((file, path)) => wanted(args, Some((file, &path)))?,
        None => wanted(args, None)?,
    }
    .ok_or_else(|| invalid("this route boots a Linux: give --kernel, --dtb and --initramfs, or a built project"))?;
    let kernel = read(&wanted.kernel)?;
    let named = wanted.dtbs.iter().find(|path| path.file_stem().and_then(|s| s.to_str()) == board.dtb.as_deref());
    let dtb = match (named, wanted.dtbs.as_slice()) {
        (Some(path), _) | (None, [path]) => read(path)?,
        _ => return Err(invalid("none of the device trees is named as the board's; give its --dtb alone")),
    };
    let mut initramfs = read(&wanted.initramfs)?;
    // The board's firmware as a second initramfs archive, as for Apple's
    // boards: from its maker's update on a MediaTek board, else by its
    // firmware recipe (a Galaxy's, from Samsung's firmware server).
    if wanted.firmware {
        match board.mediatek().ok().and_then(|m| m.firmware) {
            Some(update) => append_mediatek_firmware(store, &update, &mut initramfs, say)?,
            None if route == "mediatek-brom" => {
                return Err(invalid("--firmware: the board's data names no firmware in its maker's update"));
            }
            None if !args.firmware && !board.has_peripheral_recipe() => {
                // The project wants what there is; only --firmware insists.
                say(&format!("{} has no firmware recipe; starting without its firmware", board.display_name));
            }
            None => append_firmware(store, &board, &mut initramfs, say)?,
        }
    }

    let selector = Selector { ecid: None, location: Some(rom.location.clone()), mode: Some(rom.mode), ..Default::default() };
    let mut session = Session::start(Host, &selector, None)?;
    let device_started = Instant::now();
    let mut said = |line: &str| say(line);
    let linux = orchard_runtime::mediatek::Linux { kernel: &kernel, tree: &dtb, initramfs: &initramfs, bootargs: wanted.bootargs.as_deref() };
    orchard_runtime::zimage::boot(route, catalog, store, &board.name, &mut session, &linux, &mut said)?;
    let reached = match args.no_wait {
        true => "The start has gone out; not waited for",
        false => {
            say("Waiting for Linux");
            session.wait_for(Mode::Linux, Duration::from_secs(args.timeout))?;
            "Linux is running in RAM"
        }
    };
    Ok(Booted {
        reached,
        board: board.name,
        location: rom.location,
        route: route.to_owned(),
        through_proxy: false,
        total_seconds: started.elapsed().as_secs_f64(),
        device_seconds: device_started.elapsed().as_secs_f64(),
    }
    .into())
}

/// The route a phone in fastboot starts Linux by: its loader's. One that
/// doesn't answer takes lk2nd's, which says what is wrong.
fn phone_route(phone: &Option<Device>) -> Option<&'static str> {
    let unit = phone.as_ref().and_then(orchard_runtime::lk2nd::unit);
    Some(unit.map_or("lk2nd", |unit| unit.loader.route()))
}

/// The one device (of those the device flags leave; the person's choice of
/// several) waiting in m1n1's proxy, with the board its device tree names:
/// a start goes through that m1n1 instead of a DFU round. None where no
/// device waits there, several do and nobody chooses, or a device is in
/// DFU mode too (that one is meant).
pub(crate) fn parked(global: &Global) -> Option<Device> {
    let devices = orchard_usb::list().ok()?;
    let selector = global.selector(None);
    // m1n1 names its board only through its proxy: the board flag is
    // checked once the device tree was read.
    let unboarded = Selector { board: None, ..selector.clone() };
    if devices.iter().filter(|d| selector.matches(d)).any(|d| d.mode == Mode::Dfu) {
        return None;
    }
    let waiting: Vec<Device> = devices
        .iter()
        .filter(|d| d.mode == Mode::M1n1 && d.identity.ecid.is_some() && unboarded.matches(d))
        .map(|d| match selector.board.is_some() {
            true => orchard_device::m1n1_board::with_board(d),
            false => d.clone(),
        })
        .filter(|d| selector.board.is_none() || selector.matches(d))
        .collect();
    match selector.choose(&waiting.iter().collect::<Vec<_>>()) {
        Ok(Choice::One(i)) if selector.board.is_some() => Some(waiting[i].clone()),
        Ok(Choice::One(i)) => Some(orchard_device::m1n1_board::with_board(&waiting[i])),
        _ => None,
    }
}

/// The session on a device `parked` found, and what it is.
pub(crate) fn parked_session(catalog: &Catalog, found: &Device) -> Result<(Session<Host>, orchard_flow::Device)> {
    let seen = orchard_runtime::identify(catalog, found)
        .filter(|seen| !seen.device.board.is_empty())
        .ok_or_else(|| Error::new(Code::Unsupported, "the device waiting in m1n1 is no board the data knows").hint("put it in DFU mode"))?;
    if seen.device.arm {
        return Err(Error::new(Code::Unsupported, "a 32-bit board's m1n1 starts Linux only from what is packed behind it").hint("put the device in DFU mode"));
    }
    let selector = Selector { ecid: found.identity.ecid.clone(), location: Some(found.location.clone()), mode: Some(Mode::M1n1), ..Default::default() };
    Ok((Session::start(Host, &selector, None)?, seen.device))
}

pub(crate) fn find(global: &Global, wait: Duration) -> Result<Device> {
    find_in(global, wait, false)
}

/// As [`find`]; with `pongo` a device that already runs Pongo is taken too
/// (Orchard's Pongo names the device as the boot ROM does).
pub(crate) fn find_in(global: &Global, wait: Duration, pongo: bool) -> Result<Device> {
    let until = Instant::now() + wait;
    let selector = global.selector(None);
    loop {
        let devices = orchard_usb::list().map_err(usb::error)?;
        let candidates: Vec<&Device> = devices
            .iter()
            .filter(|device| (device.mode == Mode::Dfu || (pongo && device.mode == Mode::Pongo)) && selector.matches(device))
            .collect();
        match selector.choose(&candidates)? {
            Choice::One(i) if candidates[i].identity.ecid.is_some() => return Ok(candidates[i].clone()),
            Choice::One(_) => return Err(invalid("the device in DFU mode does not report its ECID")),
            Choice::Nothing if Instant::now() < until => std::thread::sleep(Duration::from_millis(250)),
            Choice::Nothing => return Err(Error::new(Code::NoDevice, "no device in DFU mode").hint("put the device in DFU mode; --wait SECONDS waits for it")),
            Choice::Several(n) => return Err(Error::new(Code::Ambiguous, format!("{n} devices in DFU mode")).hint(orchard_device::select::NAME_ONE)),
        }
    }
}

/// Whether `device`, in DFU mode, waits for a board to enter its boot ROM:
/// its chip's is entered by one (`usbliter8`), and no exploit has marked it.
fn board_enters(catalog: &Catalog, device: &Device) -> bool {
    let entry = orchard_runtime::identify(catalog, device)
        .and_then(|seen| catalog.board(&seen.device.board).ok())
        .and_then(|board| catalog.board_chip(&board).ok())
        .map(|chip| chip.entry.clone())
        .unwrap_or_default();
    !entry.is_empty() && device.identity.pwned.is_none()
}

/// `found` again, once it is in pwned DFU mode, waited for up to `most`
/// in what `list` shows.
fn wait_pwned(found: &Device, most: Duration, mut list: impl FnMut() -> Result<Vec<Device>>) -> Result<Device> {
    let until = Instant::now() + most;
    loop {
        let pwned = list()?.into_iter().find(|device| {
            device.mode == Mode::Dfu && device.identity.pwned.is_some() && hex(device.identity.ecid.as_deref()) == hex(found.identity.ecid.as_deref())
        });
        match pwned {
            Some(device) => return Ok(device),
            None if Instant::now() < until => std::thread::sleep(Duration::from_millis(250)),
            None => {
                return Err(Error::new(Code::NeedsInput, "the device is not in pwned DFU mode")
                    .hint("put it in pwned DFU mode, then run this again; `orchard devices` shows it under Pwned, and ORCHARD_PWNED_DFU_SECONDS sets how long orchard waits"))
            }
        }
    }
}

fn hex(text: Option<&str>) -> Option<u64> {
    let text = text?;
    u64::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

/// `--pongo`, read once so that a wrong path ends the run before the device
/// is waited for.
fn local_pongo(args: &Args) -> Result<Option<PathBuf>> {
    args.build.pongo().map(|path| read(path).map(|_| path.to_owned())).transpose()
}

fn through_pongo(route: &str) -> bool {
    matches!(route, "palera1n" | "checkra1n")
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).context(path.display())
}

fn invalid(message: &str) -> Error {
    Error::new(Code::InvalidInput, message)
}

#[derive(Serialize)]
struct Booted {
    reached: &'static str,
    board: String,
    location: String,
    route: String,
    through_proxy: bool,
    total_seconds: f64,
    device_seconds: f64,
}

impl Report for Booted {
    fn human(&self) -> Vec<u8> {
        format!(
            "{} on {} at {}, by the {} route{}\nTotal: {:.1} s; device work: {:.1} s\n",
            self.reached,
            self.board,
            self.location,
            self.route,
            if self.through_proxy { ", the kernel through m1n1's proxy" } else { "" },
            self.total_seconds,
            self.device_seconds,
        )
        .into_bytes()
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
