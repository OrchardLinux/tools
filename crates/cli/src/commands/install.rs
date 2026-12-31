//! `orchard install` and `orchard launch`: the graphical installer's flow
//! and runtime (crates/flow, crates/runtime) in the terminal, drawn as the T
//! mockups in installer-app.pen. Resizing iPadOS is opt-in (--split): without
//! it the system goes into the existing split. Every question has a flag;
//! without a terminal nothing is asked and a missing answer ends the run
//! (exit 5) naming the flag. With --json each step is one JSON object per line
//! on stdout; the words for people go to the terminal.
use crate::args::Global;
use super::term::{bar, gradient, s, spans_width, text_width, KeyReader, Span, Term, Typed, BLUE, FG, GREEN, MUTED, RED, SUB, TITLE, TRACK, YELLOW};
use orchard_flow::recovery::{self, Phase, Run};
use orchard_flow::{Again, App, Event, Flow, Layout, Link, Sequence, State, UsbMode};
use orchard_runtime::disk_file::{Clash, DiskFile};
use orchard_runtime::driver::{self, Observer, Options};
use orchard_runtime::release::{Access, Platform, Receipt};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

/// Outcomes, as the exit status.
#[derive(Clone, Copy)]
pub(super) enum Exit {
    Done = 0,
    Usage = 2,
    NoDevice = 3,
    Unsupported = 4,
    NeedsInput = 5,
    Failed = 6,
    Network = 7,
    Interrupted = 8,
}

#[derive(clap::Args)]
pub struct InstallArgs {
    /// The distribution: its name on OrchardLinux, the URL of its release index or
    /// of one release's manifest, or such a file; in a distribution checkout
    /// the default is its last build
    pub source: Option<String>,
    /// The release index to install from (instead of SOURCE)
    #[arg(long)]
    pub index: Option<String>,
    /// With a system's name: which of its channels, by the name the system
    /// gives it (Omarchy A: edge or stable); asked where it has several,
    /// else its first
    #[arg(long, value_name = "CHANNEL", requires = "source")]
    pub channel: Option<String>,
    /// Resize iPadOS first (opt-in): the system's space in GB, or leave the
    /// number out to see the storage and choose. Without --split the system
    /// goes into the existing split.
    #[arg(long, num_args = 0..=1, value_name = "GB")]
    pub split: Option<Option<u32>>,
    /// Don't resize and don't ask: the system goes into the existing split
    #[arg(long, conflicts_with_all = ["split", "access", "dopamine", "amethyst", "ramdisk"])]
    pub no_split: bool,
    /// iPadOS 12 to 14: remove its system snapshot without asking (restarting
    /// first where iPadOS runs from it); asked when not given
    #[arg(long)]
    pub remove_snapshot: bool,
    /// Install into a disk file on this computer instead of the device's
    /// storage: FILE, else <distribution>-<board>.img in Orchard's disks
    /// folder. The device and iPadOS stay as they are
    #[arg(long, num_args = 0..=1, value_name = "FILE", conflicts_with_all = ["split", "no_split"])]
    pub disk: Option<Option<PathBuf>>,
    /// With --disk: a disk file of that name is there already; erase it and
    /// install onto a new one in its place
    #[arg(long, requires = "disk", conflicts_with = "another")]
    pub replace: bool,
    /// With --disk: a disk file of that name is there already; make a
    /// second one beside it (-2, -3 …)
    #[arg(long, requires = "disk")]
    pub another: bool,
    /// Answer yes to every question: erasing the partitions after iPadOS,
    /// removing a system snapshot. The steps into DFU mode still wait for
    /// Enter: the buttons are held by a person
    #[arg(long)]
    pub yes: bool,
    /// Allow SSH from this computer (import its keys)
    #[arg(long)]
    pub ssh: bool,
    /// Allow USB debugging from this computer (with its adb key), for a
    /// system whose way in that is (Android)
    #[arg(long, conflicts_with = "ssh")]
    pub usb_debugging: bool,
    /// Don't allow SSH or USB debugging and don't ask
    #[arg(long, conflicts_with_all = ["ssh", "usb_debugging"])]
    pub no_ssh: bool,
    /// The account's password: a file, or - for the first line of stdin; asked when not given
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// The lock screen PIN (6 digits): a file, or - for stdin; asked when not given
    #[arg(long)]
    pub pin_file: Option<PathBuf>,
    /// The boot route from DFU mode (ibss, palera1n, checkra1n, ...);
    /// otherwise ORCHARD_BOOT, else the first that fits the device: ibss,
    /// the default wherever it works
    #[arg(long, value_name = "ROUTE")]
    pub boot: Option<String>,
    /// Linux: run the exploit on one CPU core and keep the others busy until
    /// it is through, for computers where it only succeeds under load (also
    /// ORCHARD_BUSY_CPU=1)
    #[arg(long)]
    pub busy_cpu: bool,
    /// How iPadOS is resized: ramdisk (from Apple's restore system, without
    /// starting it), or entered by palera1n, checkra1n, dopamine or
    /// amethyst; with none named, the first that fits the device (ramdisk
    /// on A7 to A10X with iOS 12 or later)
    #[arg(long, value_name = "ROUTE", value_parser = ACCESS_ROUTES)]
    pub access: Option<String>,
    #[command(flatten)]
    pub access_short: AccessOnlyFlags,
    /// With --access ramdisk: a folder with the route's programs in place
    /// of the companion's (also ORCHARD_RAMDISK_FILES)
    #[arg(long, hide = true, value_name = "DIR", env = "ORCHARD_RAMDISK_FILES")]
    pub ramdisk_files: Option<PathBuf>,
    /// A Pongo to use instead of the release's, as `orchard run --pongo`
    #[arg(long, hide = true, value_name = "FILE", env = "ORCHARD_PONGO")]
    pub pongo: Option<PathBuf>,
    /// The iPadOS or iOS version on the device, where it can't say (DFU and
    /// recovery mode): 14, 15.8, ...; asked when not given
    #[arg(long, value_name = "VERSION")]
    pub ios: Option<String>,
    /// dopamine, amethyst: the Apple ID that signs the helper app; asked
    /// when needed
    #[arg(long, value_name = "ID")]
    pub apple_id: Option<String>,
    /// dopamine, amethyst: the Apple ID's password: a file, or - for the
    /// first line of stdin; asked when needed
    #[arg(long, value_name = "FILE")]
    pub apple_password_file: Option<PathBuf>,
    #[command(flatten)]
    pub tool: ToolFlags,
    /// The Orchard the device gets (kernel, boot files, board data): dev, the
    /// newest dev build (the default); latest, orchard's newest release; or
    /// one release (v0.3.25). The device keeps following dev or the releases
    /// with its updates. Otherwise ORCHARD_VERSION, else dev
    #[arg(long, value_name = "VERSION", value_parser = parse_orchard)]
    pub orchard: Option<orchard_flow::Orchard>,
    #[command(flatten)]
    pub short: BootOnlyFlags,
    #[command(flatten)]
    pub kdfu: KdfuFlags,
    /// Seconds to wait for each step the person does (DFU mode, a cable); 0 waits for ever
    #[arg(long, default_value = "0")]
    pub wait: u64,
    /// Write the full run log here (also the runtime's own messages)
    #[arg(long)]
    pub log: Option<PathBuf>,
    /// A scripted device instead of USB (development, tests)
    #[arg(long, hide = true, value_enum, value_name = "CASE", num_args = 0..=1, require_equals = true, default_missing_value = "fresh")]
    pub demo: Option<crate::args::DemoInstall>,
    /// A local m1n1 instead of the published one: the plain build for
    /// palera1n and checkra1n, the Mach-O build for ibss
    #[arg(long, value_name = "FILE")]
    pub m1n1: Option<PathBuf>,
    /// Install the release with the kernel built from this kernel tree, as
    /// build --kernel builds it, instead of the release's own
    #[arg(long, value_name = "DIR", conflicts_with = "demo")]
    pub kernel: Option<PathBuf>,
    /// Where the install system's tools (its boot hook, the USB receiver,
    /// install_device.py) come from: published, the chosen Orchard's build;
    /// checkout, made from the orchard checkout ORCHARD_DATA or --data names,
    /// as orchard's CI makes them. Default: checkout with --kernel when the
    /// data is an orchard checkout, else published
    #[arg(long, value_name = "FROM", value_enum, conflicts_with = "demo")]
    pub install_tools: Option<ToolsFrom>,
}

/// Where the install system's tools come from (`--install-tools`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ToolsFrom {
    /// The chosen Orchard's published build.
    Published,
    /// Made here from the orchard checkout the data is.
    Checkout,
}

/// Where this install takes its install tools from: as asked, else from the
/// checkout when a kernel of its own is installed with an orchard checkout's
/// recipes (its tools then fit that checkout's layer), else the published
/// ones. Asked for a checkout the data isn't, it is an error: the published
/// tools are never taken in their place.
fn install_tools_from(asked: Option<ToolsFrom>, kernel: bool, data: Option<&Path>) -> Result<ToolsFrom, String> {
    let checkout = data.is_some_and(orchard_build::install_tools::is_checkout);
    match asked {
        Some(ToolsFrom::Checkout) if !checkout => Err(match data {
            Some(path) => format!("--install-tools checkout: {} is not an orchard git checkout", path.display()),
            None => "--install-tools checkout needs an orchard checkout: set ORCHARD_DATA or --data".to_owned(),
        }),
        Some(asked) => Ok(asked),
        None if kernel && checkout => Ok(ToolsFrom::Checkout),
        None => Ok(ToolsFrom::Published),
    }
}

/// kDFU from the device's own jailbroken iOS (32-bit boards whose board
/// data enters by `kdfu`, such as the iPhone 5): the installer signs in as
/// root over the cable and runs kloader with the board's patched iBSS.
#[derive(clap::Args)]
pub struct KdfuFlags {
    /// Don't take a device running iOS into kDFU; wait for it in kDFU instead
    #[arg(long)]
    pub no_kloader: bool,
    /// A kloader to copy to the device instead of Orchard's embedded build:
    /// the file, or the folder ios-kloader/build.sh built it into
    #[arg(long, value_name = "FILE|DIR")]
    pub kloader: Option<PathBuf>,
    /// iOS's root password: a file, or - for the first line of stdin. Tried
    /// when no key signs in; without it alpine (iOS's default) is tried, and
    /// the password is asked only when iOS turns that down
    #[arg(long, value_name = "FILE", conflicts_with = "ios_password")]
    pub ios_password_file: Option<PathBuf>,
    /// iOS's root password on the command line (other users can see it;
    /// prefer --ios-password-file)
    #[arg(long, value_name = "PASSWORD")]
    pub ios_password: Option<String>,
    /// A private key that signs in to iOS as root; otherwise ORCHARD_IOS_KEY,
    /// Orchard's key for this computer and ssh's own
    #[arg(long, value_name = "FILE")]
    pub ios_key: Option<PathBuf>,
    /// iPhone 5: the iOS-side resize helper (resize-hfs's device/ios8-n42
    /// build) that shrinks iOS's Data to 3 GiB before the install; with
    /// --split it runs, else the install stops where Data takes the flash
    #[arg(long, value_name = "FILE", env = "ORCHARD_IOS_RESIZE")]
    pub ios_resize: Option<PathBuf>,
}

impl KdfuFlags {
    /// Hands the flags to the runtime.
    pub(crate) fn apply(&self) -> Result<(), String> {
        use orchard_runtime::kloader;
        if let Some(path) = &self.kloader {
            let Some(file) = kloader::binary_at(path) else {
                return Err(format!("--kloader {}: no kloader there (a file, or a folder with kloader in it)", path.display()));
            };
            kloader::set_binary(Some(file));
        }
        if let Some(path) = &self.ios_key {
            kloader::set_key(Some(path.clone()));
        }
        if let Some(path) = &self.ios_resize {
            if !path.is_file() {
                return Err(format!("--ios-resize {}: no such file", path.display()));
            }
            kloader::set_resize_helper(Some(path.clone()));
        }
        let password = match (&self.ios_password, &self.ios_password_file) {
            (Some(p), _) => {
                orchard_cache::runlog::secret(p);
                Some(p.clone())
            }
            (None, Some(file)) => Some(read_secret(file)?),
            (None, None) => None,
        };
        kloader::set_password(password.filter(|p| !p.is_empty()));
        Ok(())
    }
}

/// How the tools that start a device from DFU mode are run.
#[derive(clap::Args)]
pub struct ToolFlags {
    /// The palera1n to run: 3 (the 3.0 beta) or 2.4; otherwise
    /// ORCHARD_PALERA1N_BETA
    #[arg(long, value_name = "VERSION", value_parser = ["3", "2.4"])]
    pub palera1n_version: Option<String>,
    /// Linux: seconds after which a device that dropped off USB during the
    /// start has its port reset (up to 15); 0 never. Otherwise
    /// ORCHARD_PORT_RESET_SECONDS, else 10
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u8).range(0..=15))]
    pub port_reset: Option<u8>,
}

fn parse_orchard(text: &str) -> Result<orchard_flow::Orchard, String> {
    orchard_flow::Orchard::parse(text).ok_or_else(|| format!("{text} is not dev, latest or a release (v0.3.25)"))
}

/// The access routes `install --access` runs: each has its helper in
/// [`access_helper`]. A route the board data names but this list lacks is
/// refused when the command line is read, never run as another one.
const ACCESS_ROUTES: [&str; 5] = ["palera1n", "checkra1n", "dopamine", "amethyst", "ramdisk"];

/// The helper of an access route, by its name; None for one this version
/// does not run.
pub(super) fn access_helper(route: &str) -> Option<orchard_flow::Helper> {
    use orchard_flow::Helper;
    match route {
        "palera1n" => Some(Helper::Palera1n),
        "checkra1n" => Some(Helper::Checkra1n),
        "dopamine" => Some(Helper::Dopamine),
        "amethyst" => Some(Helper::Amethyst),
        "ramdisk" => Some(Helper::Ramdisk),
        _ => None,
    }
}

/// What the user does on the device once the helper app is on it, and the
/// note under it. Amethyst's iOS 12 and 13 have no Developer Mode, and its
/// first run restarts the device once (tools#115).
pub(super) fn helper_steps(helper: Option<orchard_flow::Helper>) -> (&'static [&'static str], &'static str) {
    if helper == Some(orchard_flow::Helper::Amethyst) {
        return (
            &["Trust your Apple ID in Settings > General > Profiles & Device Management", "Open Orchard Installer and tap Continue"],
            "Your iPad restarts once. Open Orchard Installer again when it's back.",
        );
    }
    (
        &[
            "Turn on Developer Mode in Settings > Privacy & Security, if it isn't on yet. Your iPad restarts. Confirm Turn On.",
            "Trust your Apple ID in Settings > General > VPN & Device Management",
            "Open Orchard Installer and tap Continue",
        ],
        "The screen restarts once after step 3. If Orchard Installer doesn't open again by itself, reopen it within 20 seconds.",
    )
}

/// The flow's Options from the flags; None when none of them was given, so
/// the environment's switches count as before.
pub(super) fn flow_options(access: Option<&str>, boot: Option<&str>, tool: &ToolFlags, orchard: Option<&orchard_flow::Orchard>, busy_cpu: bool, kloader: bool) -> Result<Option<orchard_flow::Options>, String> {
    use orchard_flow::Palera1n;
    let env = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let orchard = match (orchard, env("ORCHARD_VERSION")) {
        (Some(chosen), _) => Some(chosen.clone()),
        (None, Some(text)) => Some(parse_orchard(&text).map_err(|e| format!("ORCHARD_VERSION: {e}"))?),
        (None, None) => None,
    };
    if access.is_none() && tool.palera1n_version.is_none() && tool.port_reset.is_none() && orchard.is_none() && boot.is_none() && kloader {
        return Ok(None);
    }
    let helper = match access {
        Some(route) => Some(access_helper(route).ok_or_else(|| format!("this version does not run the {route} access route"))?),
        None => None,
    };
    let two = match tool.palera1n_version.as_deref() {
        Some(version) => version == "2.4",
        None => env("ORCHARD_PALERA1N_BETA").as_deref() == Some("0"),
    };
    let seconds = tool.port_reset.or_else(|| env("ORCHARD_PORT_RESET_SECONDS")?.parse::<f64>().ok().map(|s| s.clamp(0., 15.).round() as u8)).unwrap_or(10);
    Ok(Some(orchard_flow::Options {
        helper,
        // The route named with --boot (or its short forms, or ORCHARD_BOOT):
        // the flow has to know it too, since it decides by it whether other
        // devices on USB hold a start up (the ibss route is addressed), and
        // which tool it fetches: on a board whose default is ibss,
        // --palera1n must reach the flow as much as the start.
        start: boot.map(str::to_owned).or_else(orchard_runtime::flags::chosen_boot).or_else(|| env("ORCHARD_BOOT")).and_then(|b| match b.as_str() {
            "ibss" => Some(orchard_flow::Start::Ibss),
            "checkra1n" => Some(orchard_flow::Start::Checkra1n),
            "palera1n" => Some(orchard_flow::Start::Palera1n),
            _ => None,
        }),
        palera1n: if two { Palera1n::Two } else { Palera1n::Three },
        port_reset: (seconds > 0).then_some(seconds),
        busy_cpu: busy_cpu || orchard_runtime::flags::busy_cpu(),
        stop_in_dfu: false,
        restart_linux: false,
        orchard: orchard.unwrap_or_default(),
        kloader,
        skip_recovery: false,
        // Running a command is no press for a restart into recovery mode:
        // each waits for Enter on the round's steps.
        wait_for_start: true,
        // The program's, kept from the start's Options (SetOptions).
        from_proxy: false,
        only_room: false,
        asks_linux_password: false,
        recommend_named: false,
        asks_passcode_history: false,
        settles_storage: false,
        leaves_recovery: false,
        reconnects: false,
        picks_device: false,
        leaves_proxy: false,
        quiet_fetches: false,
    }))
}

/// `--ios VERSION` as the version question's answer: below 15 or not.
pub(super) fn ios_answer(version: &str) -> Option<orchard_flow::OsVersion> {
    let major: u32 = version.trim().split('.').next()?.parse().ok()?;
    Some(if major < 15 { orchard_flow::OsVersion::Below15 } else { orchard_flow::OsVersion::AtLeast15 })
}

/// "iPad", "iPhone", "iPod touch" or "Apple TV".
fn kind_of(device: &orchard_flow::Device) -> &'static str {
    use orchard_flow::Model;
    match device.model {
        Model::IpadHome | Model::IpadNoHome => "iPad",
        Model::IphoneHome | Model::IphoneNoHome => "iPhone",
        Model::Ipod => "iPod touch",
        Model::AppleTvRemote | Model::AppleTvCable => "Apple TV",
        Model::FireTvStick => "Fire TV Stick",
        Model::Galaxy => "Galaxy",
    }
}

/// "Starting Omarchy on this iPhone needs usbliter8".
fn board_notice(out: &mut Out, device: &orchard_flow::Device) {
    let kind = kind_of(device);
    out.warn(format!("Starting {} on this {kind} needs usbliter8", orchard_flow::system_name()));
    out.sub(format!("You need an RP2350 board with usbliter8 on it, connected between this {kind} and the computer."));
}

/// A device the flow can't go on with as it is: what it is in, and what
/// the person does next. The end of the run where nothing they do helps.
fn found_stop(out: &mut Out, device: &orchard_flow::Device, mode: UsbMode, view: &orchard_flow::rules::FoundView, wait: u64) -> Option<(Exit, &'static str, String)> {
    use orchard_flow::rules::Next as Then;
    out.term.live(None);
    out.term.blank();
    out.term.line(vec![s(format!("  {}  ", device.name), SUB), s(found_in(mode), YELLOW)]);
    match view.next {
        Then::VersionUnsupported => {
            let ranges: Vec<String> = device
                .routes
                .access
                .iter()
                .flat_map(|a| &a.versions)
                .map(|(from, to)| match to {
                    Some(to) => format!("{from} to {to}"),
                    None => format!("{from} or later"),
                })
                .collect();
            let said = orchard_flow::for_device("This iPadOS version isn't supported yet");
            out.fail(said);
            out.sub(orchard_flow::for_device(&format!("Making room on this iPad needs iPadOS {}.", ranges.join(" or "))).to_owned());
            out.muted("Supported devices: https://github.com/OrchardLinux/orchard/blob/main/docs/compatibility.md");
            return Some((Exit::Unsupported, "unsupported-version", said.to_owned()));
        }
        Then::PasscodeBlocksPalera1n => {
            let said = "Turn off the passcode to use palera1n";
            out.fail(said);
            out.sub(orchard_flow::rules::passcode_message(device));
            if orchard_flow::rules::helper_fit(device, orchard_flow::Helper::Dopamine) == orchard_flow::rules::Fit::Yes {
                out.sub("Or use Dopamine, which keeps your passcode (leave out --access palera1n, or pass --dopamine).");
            }
            return Some((Exit::NeedsInput, "passcode", said.to_owned()));
        }
        Then::LinuxSteps => {
            // `orchard dfu enter` on a device running Orchard Linux (a RAM
            // payload or an installed system). The boot ROM only enters DFU
            // mode from the buttons, so show the full hold; there is no
            // guided restart from recovery mode here.
            dfu_block(
                out,
                orchard_flow::for_device("Put your iPad in DFU mode"),
                Some("Linux can't enter DFU mode by itself; the buttons do the restart."),
                device.sequence,
                Some(&device.name),
                wait,
            );
            return None;
        }
        Then::LinuxRunning => {
            out.event(json!({"event": "needs", "action": "shut-down-linux", "device": device.name}));
            out.heading("Linux is running", None);
            out.sub(orchard_flow::linux_running_text(device.model));
        }
        _ => {
            let steps = orchard_flow::restart_steps(device.sequence);
            out.event(json!({"event": "needs", "action": "restart", "device": device.name, "steps": steps}));
            out.heading("Next, restart it normally", None);
            out.sub(format!("{}{}.", steps[..1].to_uppercase(), &steps[1..]));
            if view.board_notice {
                board_notice(out, device);
            }
        }
    }
    out.term.live_restart(vec![s(orchard_flow::for_device("Waiting for it to start iPadOS"), SUB)]);
    None
}

/// Short forms of `--access ROUTE`, as `orchard resize` has them, for the
/// routes whose names are no boot route's: palera1n and checkra1n are both,
/// so they have no short form on this command (as [`BootOnlyFlags`] has
/// none for them): `--access` or `--boot` says which is meant.
#[derive(clap::Args)]
#[group(multiple = false)]
pub struct AccessOnlyFlags {
    /// Short for --access dopamine
    #[arg(long, conflicts_with = "access")]
    pub dopamine: bool,
    /// Short for --access amethyst
    #[arg(long, conflicts_with = "access")]
    pub amethyst: bool,
    /// Short for --access ramdisk
    #[arg(long, conflicts_with = "access")]
    pub ramdisk: bool,
}

impl AccessOnlyFlags {
    pub fn route(&self) -> Option<&'static str> {
        [(self.dopamine, "dopamine"), (self.amethyst, "amethyst"), (self.ramdisk, "ramdisk")].into_iter().find_map(|(set, name)| set.then_some(name))
    }
}

impl InstallArgs {
    /// The boot route: `--boot`, or one of its short forms.
    pub(super) fn boot_route(&self) -> Option<&str> {
        self.boot.as_deref().or(self.short.route())
    }

    /// The access route named: `--access`, or its short form.
    pub fn access_route(&self) -> Option<&str> {
        self.access.as_deref().or(self.access_short.route())
    }
}

/// Short forms of `--boot ROUTE` where the command takes boot routes only.
#[derive(clap::Args)]
#[group(multiple = false)]
pub struct BootFlags {
    /// Short for --boot ibss, the default wherever it works
    #[arg(long, conflicts_with = "boot")]
    pub ibss: bool,
    /// Short for --boot palera1n
    #[arg(long, conflicts_with = "boot")]
    pub palera1n: bool,
    /// Short for --boot checkra1n
    #[arg(long, conflicts_with = "boot")]
    pub checkra1n: bool,
}

impl BootFlags {
    pub fn route(&self) -> Option<&'static str> {
        [(self.ibss, "ibss"), (self.palera1n, "palera1n"), (self.checkra1n, "checkra1n")]
            .into_iter()
            .find_map(|(set, name)| set.then_some(name))
    }
}

/// Short forms of `--boot ROUTE` on a command that also takes access
/// routes: only the routes that are boot routes and nothing else.
#[derive(clap::Args)]
#[group(multiple = false)]
pub struct BootOnlyFlags {
    /// Short for --boot ibss, the default wherever it works
    #[arg(long, conflicts_with = "boot")]
    pub ibss: bool,
}

impl BootOnlyFlags {
    fn route(&self) -> Option<&'static str> {
        self.ibss.then_some("ibss")
    }
}

#[derive(clap::Args)]
pub struct LaunchArgs {
    /// Use the m1n1 proxy already connected on USB.
    /// With --m1n1 or --index, or where the m1n1 that runs can't start the
    /// system, the device restarts into iOS and starts again from there.
    #[arg(long, conflicts_with_all = ["boot", "demo", "disk", "ibss", "palera1n", "checkra1n"])]
    pub from_proxy: bool,
    /// Only list the installed systems (with --disk FILE: that file's)
    #[arg(long, conflicts_with = "entry")]
    pub list: bool,
    /// Start exactly this boot entry
    #[arg(long)]
    pub entry: Option<String>,
    /// The boot route from DFU mode (ibss, palera1n, checkra1n, ...);
    /// otherwise ORCHARD_BOOT, else the first that fits the device: ibss,
    /// the default wherever it works
    #[arg(long, value_name = "ROUTE")]
    pub boot: Option<String>,
    /// Linux: run the exploit on one CPU core and keep the others busy until
    /// it is through, for computers where it only succeeds under load (also
    /// ORCHARD_BUSY_CPU=1)
    #[arg(long)]
    pub busy_cpu: bool,
    #[command(flatten)]
    pub tool: ToolFlags,
    #[command(flatten)]
    pub short: BootFlags,
    #[command(flatten)]
    pub kdfu: KdfuFlags,
    /// Seconds to wait for DFU mode; 0 waits for ever
    #[arg(long, default_value = "0")]
    pub wait: u64,
    /// With --disk: approve putting lk2nd into a Galaxy's boot partition
    /// from Samsung's download mode without asking (Android no longer starts)
    #[arg(long)]
    pub yes: bool,
    /// End at once (status 5) where the device has to be in pwned DFU mode
    /// first and is not, instead of waiting for it (ORCHARD_PWNED_DFU_SECONDS)
    #[arg(long)]
    pub no_wait: bool,
    /// Write the full run log here (also the runtime's own messages)
    #[arg(long)]
    pub log: Option<PathBuf>,
    /// A scripted device instead of USB (development, tests): start (one
    /// system), choose (several), nothing (none installed), again (the
    /// first try ends in recovery mode)
    #[arg(long, hide = true, value_enum, value_name = "CASE", num_args = 0..=1, require_equals = true, default_missing_value = "start")]
    pub demo: Option<crate::args::DemoLaunch>,
    /// A local m1n1 instead of the published one: the plain build for
    /// palera1n and checkra1n, the Mach-O build for ibss
    #[arg(long, value_name = "FILE")]
    pub m1n1: Option<PathBuf>,
    /// The release the system was installed from (a URL, an index.toml or a
    /// distribution name, as install's SOURCE): a 32-bit board starts that
    /// release's m1n1
    #[arg(long, value_name = "SOURCE", conflicts_with = "m1n1")]
    pub index: Option<String>,
    /// Start the system installed into a disk file on this computer
    /// (install --disk), and serve the file until it shuts down: FILE, else
    /// the disks folder's one made with this device. The device is in DFU
    /// mode, or waits in m1n1's proxy
    #[arg(long, num_args = 0..=1, value_name = "FILE", conflicts_with = "demo")]
    pub disk: Option<Option<PathBuf>>,
}

/// SOURCE as a system's name in orchard's list (`omarchy-a`): not a URL or a
/// file, and no --index.
fn named_system(args: &InstallArgs) -> Option<String> {
    let source = args.source.as_deref().filter(|_| args.index.is_none())?;
    let plain = !source.is_empty() && source.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    (plain && !std::path::Path::new(source).exists()).then(|| source.to_owned())
}

/// orchard's list of systems, from ORCHARD's build (the demo's own with
/// --demo). None where it can't be read.
pub(super) fn systems(global: &Global, orchard: &orchard_flow::Orchard, demo: bool) -> Option<Vec<orchard_runtime::distributions::Distribution>> {
    // A release carries no demo: there, --demo stops at the start.
    #[cfg(debug_assertions)]
    if demo {
        return Some(orchard_runtime::demo::systems());
    }
    #[cfg(not(debug_assertions))]
    let _ = demo;
    let executor = list_executor(global)?;
    executor.set_orchard(orchard);
    orchard_runtime::distributions::fetch(&executor).ok()
}

/// An executor that only reads (the list, the board data).
pub(super) fn list_executor(global: &Global) -> Option<orchard_runtime::exec::Executor> {
    let (tx, _rx) = mpsc::channel();
    let mut options = Options::new(App::Installer);
    options.data = global.data.clone();
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    options.executor(tx).ok()
}

/// Whether the device to install on is a 32-bit board, where that is known
/// before anything starts: a lone device (or the one named) that its boot
/// ROM, iBoot or PongoOS names, or the demo's. None: not known until it is
/// found (a device running iOS, none yet); the run stops then.
fn device_arm(global: &Global, demo: bool) -> Option<bool> {
    // A release carries no demo: there, --demo stops at the start.
    #[cfg(debug_assertions)]
    if demo {
        return Some(orchard_runtime::demo::arm());
    }
    #[cfg(not(debug_assertions))]
    let _ = demo;
    let listed = orchard_usb::list().ok()?;
    let selector = global.selector(None);
    let apple: Vec<&orchard_usb::Device> = listed.iter().filter(|d| orchard_usb::apple_device(d) && selector.matches(d)).collect();
    let [one] = apple[..] else { return None };
    let catalog = orchard_boards::catalog::Catalog::open(&list_executor(global)?.data().ok()?).ok()?;
    let seen = orchard_runtime::identify(&catalog, one)?;
    (!seen.device.board.is_empty()).then_some(seen.device.arm)
}

/// Why a system can't be installed on a device of this architecture, if it can't.
pub(super) fn unavailable_on(system: &orchard_flow::System, arm: Option<bool>) -> Option<&str> {
    system.unavailable.why(arm?)
}

/// What a run without a system says where it doesn't ask: the names to
/// give, where orchard's list was read.
fn no_system_said(list: Option<&[orchard_runtime::distributions::Distribution]>) -> String {
    match list.filter(|l| !l.is_empty()) {
        Some(list) => format!("Which system? orchard install NAME: {}", list.iter().map(|d| d.system.id.as_str()).collect::<Vec<_>>().join(", ")),
        None => "Which system? orchard install NAME (a distribution's name, the URL of its release index, or a file)".to_owned(),
    }
}

/// The system's channel that --channel names, where it is given.
pub(super) fn channel_given(args: &InstallArgs, system: &orchard_flow::System) -> orchard_cache::Result<Option<orchard_flow::Channel>> {
    let Some(name) = args.channel.as_deref() else { return Ok(None) };
    let own = orchard_flow::Channel::parse(name).and_then(|wanted| system.named(wanted));
    own.map(Some).ok_or_else(|| {
        let has: Vec<&str> = system.channels.iter().map(|o| o.channel.name()).collect();
        orchard_cache::Error::new(orchard_cache::Code::InvalidInput, format!("{} has no channel {name}", system.name)).hint(format!("It has: {}", has.join(", ")))
    })
}

/// Which of a named system's channels: --channel, else its first. None: the
/// system isn't in orchard's list (the run says so when it starts).
fn which_channel(args: &InstallArgs, system: &str, list: Option<&[orchard_runtime::distributions::Distribution]>) -> orchard_cache::Result<Option<orchard_flow::Channel>> {
    match list.and_then(|list| orchard_runtime::distributions::find(list, system)) {
        Some(d) => Ok(channel_given(args, &d.system)?.or_else(|| Some(d.system.pick(None)))),
        None => Ok(args.channel.as_deref().and_then(orchard_flow::Channel::parse)),
    }
}

/// The distribution's release index for SOURCE: a URL or file as it is, else
/// a name on OrchardLinux (its latest release).
pub(super) fn index_for(source: &str) -> String {
    if source.contains("://") {
        return source.to_owned();
    }
    let path = std::path::Path::new(source);
    if path.is_file() {
        let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        return format!("file://{}", absolute.display());
    }
    format!("https://github.com/OrchardLinux/{source}/releases/latest/download/index.toml")
}

/// In a distribution checkout, the release its last `build` made.
fn last_build() -> Option<String> {
    let here = std::env::current_dir().ok()?;
    let (checkout, _) = orchard_build::project::find_release(&here).ok()??;
    let index = orchard_build::distro::latest(&checkout).ok()?;
    Some(format!("file://{}", index.display()))
}

/// Ctrl-C presses since the run started.
static INTERRUPTS: AtomicUsize = AtomicUsize::new(0);
/// The run log's descriptor, for the handler ([`orchard_cache::runlog::raw_fd`]).
static LOG_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// What a run ended by Ctrl-C says, on the terminal and in its log: it
/// never ends without a word.
const INTERRUPTED_SAID: &[u8] = b"\x1b[0m\n  Stopped by Ctrl-C.\n";
const INTERRUPTED_LOGGED: &[u8] = b"[ctrl-c] [shown]   Stopped by Ctrl-C.\n";

/// Ctrl-C at a question (reading stdin, which Rust restarts after a signal)
/// or a third Ctrl-C anywhere ends the run at once, terminal restored, and
/// says so.
extern "C" fn on_interrupt(_: libc::c_int) {
    let n = INTERRUPTS.fetch_add(1, Ordering::SeqCst) + 1;
    if super::term::ASKING.load(Ordering::SeqCst) || n >= 3 {
        super::term::restore_on_signal();
        // SAFETY: write and _exit are async-signal-safe.
        unsafe {
            libc::write(super::term::TTY_FD.load(Ordering::SeqCst), INTERRUPTED_SAID.as_ptr().cast(), INTERRUPTED_SAID.len());
            let log = LOG_FD.load(Ordering::SeqCst);
            if log >= 0 {
                libc::write(log, INTERRUPTED_LOGGED.as_ptr().cast(), INTERRUPTED_LOGGED.len());
            }
            libc::_exit(Exit::Interrupted as i32);
        }
    }
}

fn catch_interrupts() {
    if let Some(fd) = orchard_cache::runlog::raw_fd() {
        LOG_FD.store(fd, Ordering::SeqCst);
    }
    // SAFETY: installs a handler that only uses async-signal-safe calls.
    unsafe {
        libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t);
    }
}

/// The run's words (the terminal) and events (--json on stdout).
struct Out {
    term: Term,
    json: bool,
}

impl Out {
    fn event(&self, value: Value) {
        if self.json {
            let _ = writeln!(std::io::stdout(), "{value}");
        }
    }
    fn ok(&mut self, text: impl Into<String>) {
        self.term.line(vec![s("✓ ", GREEN), s(text, FG)]);
    }
    fn ok_note(&mut self, text: impl Into<String>, note: impl Into<String>) {
        self.term.line(vec![s("✓ ", GREEN), s(text, FG), s(format!("  {}", note.into()), MUTED)]);
    }
    fn warn(&mut self, text: impl Into<String>) {
        self.term.line(vec![s("! ", YELLOW), s(text, YELLOW)]);
    }
    fn fail(&mut self, text: impl Into<String>) {
        self.term.line(vec![s("✕ ", RED), s(text, RED)]);
    }
    fn heading(&mut self, text: impl Into<String>, note: Option<String>) {
        let mut l = vec![s(text, TITLE)];
        if let Some(n) = note {
            l.push(s(format!("  {n}"), MUTED));
        }
        self.term.line(l);
    }
    fn sub(&mut self, text: impl Into<String>) {
        self.term.line(vec![s(format!("  {}", text.into()), SUB)]);
    }
    fn muted(&mut self, text: impl Into<String>) {
        self.term.line(vec![s(format!("  {}", text.into()), MUTED)]);
    }
    /// A paragraph under a heading, wrapped at 76 columns, or at the
    /// terminal's width where that is less.
    fn para(&mut self, text: &str) {
        let columns = self.term.room().map_or(76, |room| room.saturating_sub(2).clamp(1, 76));
        for line in crate::table::wrapped(text, columns) {
            self.sub(line);
        }
    }
}

/// A secret from FILE, or the next line of stdin for "-".
pub(super) fn read_secret(path: &PathBuf) -> Result<String, String> {
    let text = if path.as_os_str() == "-" {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
        line
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?
    };
    let secret = text.lines().next().unwrap_or("").to_owned();
    orchard_cache::runlog::secret(&secret);
    Ok(secret)
}

/// The DFU steps: words with the buttons in blue, and how long each takes.
fn steps(sequence: Sequence) -> Vec<(Vec<Span>, &'static str)> {
    let t = |x: &str| s(x, FG);
    // The buttons in the app's colours: Power pink, Volume Up teal, others blue.
    let k = |x: &str| s(x, match x { "Power" => 0xbb9af7, "Volume Up" => 0x73daca, _ => BLUE });
    // The Apple TV 4K: the cable at its diagnostics port is its only USB,
    // and with it connected the power cord takes it into DFU mode (5.22).
    if sequence == Sequence::Cable {
        return recovery::power_cord_rows().iter().map(|(parts, _)| (step_words(parts).into_iter().map(|(x, c)| (x.replace("this window", "this"), c)).collect(), "")).collect();
    }
    let mut out = vec![(vec![t("Connect it to this computer with a USB cable")], "")];
    out.extend(match sequence {
        Sequence::HomePower => vec![
            (vec![t("Hold "), k("Home"), t(" and "), k("Power"), t(" together")], "~10 s"),
            (vec![t("Let go of "), k("Power"), t(", keep holding "), k("Home")], "~10 s"),
        ],
        Sequence::VolumeSequence => vec![
            (vec![t("Press "), k("Volume Up"), t(", then "), k("Volume Down")], ""),
            (vec![t("Hold "), k("Power"), t(" until the screen goes black")], "~10 s"),
            (vec![t("Keep holding "), k("Power"), t(", also hold "), k("Volume Down")], "~5 s"),
            (vec![t("Let go of "), k("Power"), t(", keep holding "), k("Volume Down")], "~10 s"),
        ],
        Sequence::VolumeDownSide => vec![
            (vec![t("Hold "), k("Volume Down"), t(" and "), k("Power"), t(" together")], "~10 s"),
            (vec![t("Let go of "), k("Power"), t(", keep holding "), k("Volume Down")], "~10 s"),
        ],
        // The Apple TV HD by hand: Menu and TV restart it, then Menu and
        // Play/Pause held as it starts take it into DFU mode.
        Sequence::MenuPlayPause => vec![
            (vec![t("Hold "), k("Menu"), t(" and "), k("TV"), t(" until the light flashes")], "~6 s"),
            (vec![t("Let go of "), k("TV"), t(", hold "), k("Menu"), t(" and "), button("Play/Pause")], "~8 s"),
        ],
        Sequence::Cable => unreachable!("returned above"),
    });
    out.push((vec![t("Let go when this changes")], ""));
    out
}

const TIPS: [(&str, &str); 4] = [
    ("Don't use Apple's USB-C to Lightning cable", "It isn't supported: starting the device fails with it. Any other USB-C to Lightning cable works, and so does a USB-A to Lightning cable."),
    ("Quit other apps that use USB", "Browsers such as Chrome, Brave and Edge, and apps such as ChatGPT, access USB devices in the background."),
    ("Try another computer", "A Mac instead of Linux, or the other way round, can behave differently over USB."),
    ("Vary the timing", "If the Apple logo appears or nothing changes, hold each step a little shorter or longer."),
];

fn plain(spans: &[Span]) -> String {
    spans.iter().map(|(t, _)| t.as_str()).collect()
}

/// The column the steps' durations and countdowns start in, after the
/// step's number.
const STEP_COLUMN: usize = 48;

/// A numbered step: NUMBER, its words, and TAIL (how long it takes, its
/// countdown) in a column after them. In ROOM columns the column moves in
/// for the whole list, as far as its widest tail (WIDEST columns) needs;
/// where a step's words don't leave room for its tail there, the tail goes
/// on a row of its own under the words, whole (a countdown's bar is never
/// broken off its seconds).
fn step_rows(number: Span, words: Vec<Span>, tail: Vec<Span>, widest: usize, room: Option<usize>) -> Vec<Vec<Span>> {
    let (lead, wide) = (spans_width(std::slice::from_ref(&number)), spans_width(&words));
    let mut row = vec![number];
    row.extend(words);
    let Some(color) = tail.first().map(|(_, color)| *color) else { return vec![row] };
    let pad = match room {
        None => STEP_COLUMN.saturating_sub(wide),
        Some(room) => {
            let column = STEP_COLUMN.min(room.saturating_sub(lead + widest.max(spans_width(&tail))));
            if wide + 2 > column {
                let mut under = vec![s(" ".repeat(lead), color)];
                under.extend(tail);
                return vec![row, under];
            }
            column - wide
        }
    };
    row.push(s(" ".repeat(pad), color));
    row.extend(tail);
    vec![row]
}

/// The tabs' row, the shown one in brackets; one under the other where
/// the row is wider than ROOM.
fn tab_rows(sequence: Sequence, room: Option<usize>) -> Vec<Vec<Span>> {
    let tab = |(tab, label): &(Sequence, &str)| match *tab == sequence {
        true => s(format!("[ {label} ]"), BLUE),
        false => s(format!("  {label}  "), MUTED),
    };
    let mut row = vec![s("  ", MUTED)];
    for of in &TABS {
        row.push(tab(of));
        row.push(s(" ", MUTED));
    }
    match room {
        Some(room) if spans_width(&row) > room => TABS.iter().map(|of| vec![s("  ", MUTED), tab(of)]).collect(),
        _ => vec![row],
    }
}

/// The DFU block (T.1, T.5): heading, the numbered steps, the live wait.
fn dfu_block(out: &mut Out, title: &str, sub: Option<&str>, sequence: Sequence, device: Option<&str>, wait: u64) {
    let list = steps(sequence);
    out.event(json!({"event": "needs", "action": "dfu", "device": device, "steps": list.iter().map(|(p, d)| format!("{}{}", plain(p), if d.is_empty() { String::new() } else { format!(" ({d})") })).collect::<Vec<_>>(), "wait_s": wait}));
    out.term.live(None);
    out.term.blank();
    out.heading(title, None);
    if let Some(sub) = sub {
        out.sub(sub);
    }
    let room = out.term.room();
    let widest = list.iter().map(|(_, duration)| text_width(duration)).max().unwrap_or(0);
    for (i, (parts, duration)) in list.iter().enumerate() {
        let tail = if duration.is_empty() { vec![] } else { vec![s(*duration, MUTED)] };
        for row in step_rows(s(format!("  {}  ", i + 1), MUTED), parts.clone(), tail, widest, room) {
            out.term.line(row);
        }
    }
    out.term.blank();
    if out.term.tty && device.is_none() {
        out.term.line(vec![s("  Other buttons? Press ", MUTED), s("n", BLUE), s(" no Home button · ", MUTED), s("7", BLUE), s(" iPhone 7 · ", MUTED), s("t", BLUE), s(" tips", MUTED)]);
    }
    out.term.live_restart(vec![s("Waiting for a device in DFU mode", SUB)]);
    out.term.keys(true);
}

/// The cells of the splitting line's bar, and the fewest it gets.
const SHRINK_BAR: usize = 20;
const SHRINK_BAR_MIN: usize = 10;

/// T.4b in the live line: the step, the bar with the released part in the
/// gradient and the running step lighter after it, the percent and what is
/// released ("Shrink iPadOS  ████▒░░░  38%  12.4 of 32 GB released").
///
/// The line is drawn again in place, so in ROOM columns it never wraps:
/// the bar gets shorter (down to SHRINK_BAR_MIN cells), then what is
/// released goes, then the bar; the step and its percent stay.
fn shrink_line(step: &str, p: &orchard_flow::SplitProgress, room: Option<usize>) -> Vec<Span> {
    let percent = format!("{}%", p.percent());
    let released = p.released_text();
    let (bar, says_released) = match room {
        None => (SHRINK_BAR, true),
        Some(room) => {
            // What the bar and "  12.4 of 32 GB released" have between them.
            let left = room.saturating_sub(text_width(step) + 2 + 2 + text_width(&percent));
            let text = 2 + text_width(&released);
            match left {
                left if left >= SHRINK_BAR_MIN + text => ((left - text).min(SHRINK_BAR), true),
                left if left >= SHRINK_BAR_MIN => (left.min(SHRINK_BAR), false),
                _ => (0, false),
            }
        }
    };
    let mut l = vec![s(format!("{step}  "), FG)];
    if bar > 0 {
        let (done, running) = p.fractions();
        let filled = ((done * bar as f32) as usize).min(bar);
        let lighter = ((running * bar as f32).round() as usize).min(bar - filled);
        let mut cells = gradient(&"█".repeat(filled.max(1)));
        cells.truncate(filled);
        l.extend(cells);
        l.push(s("▒".repeat(lighter), BLUE));
        l.push(s("░".repeat(bar - filled - lighter), TRACK));
        l.push(s(format!("  {percent}"), FG));
    } else {
        l.push(s(percent, FG));
    }
    if says_released {
        l.push(s(format!("  {released}"), SUB));
    }
    l
}

/// The cells of the bar while the system is written, and the fewest it gets.
const WRITE_BAR: usize = 32;
const WRITE_BAR_MIN: usize = 10;

/// The write's row: the bar, the percent, what is being done, and a note
/// after it (the speed, the step). In ROOM columns it never wraps (the live
/// line is drawn again in place): the bar gets shorter (down to
/// WRITE_BAR_MIN cells), then the note goes (CUT: is cut with "…" while
/// some of it fits), then the bar; the percent and LABEL stay.
fn write_line(percent: usize, label: &str, note: Option<&str>, cut: bool, room: Option<usize>) -> Vec<Span> {
    let said = format!("{percent:>3}%");
    let noted = note.map_or(0, |note| 2 + text_width(note));
    let (cells, note) = match room {
        None => (WRITE_BAR, note.map(str::to_owned)),
        Some(room) => {
            // What the bar and the note have between them.
            let left = room.saturating_sub(2 + text_width(&said) + 2 + text_width(label));
            match left {
                left if left >= WRITE_BAR_MIN + noted => ((left - noted).min(WRITE_BAR), note.map(str::to_owned)),
                left if cut && left >= WRITE_BAR_MIN + 2 + 6 => (WRITE_BAR_MIN, note.map(|note| cut_end(note, left - WRITE_BAR_MIN - 2))),
                left if left >= WRITE_BAR_MIN => (left.min(WRITE_BAR), None),
                _ => (0, None),
            }
        }
    };
    let mut l = Vec::new();
    if cells > 0 {
        l.extend(bar((percent * cells / 100).min(cells), cells));
        l.push(s(format!("  {said}"), FG));
    } else {
        l.push(s(said.trim_start().to_owned(), FG));
    }
    l.push(s(format!("  {label}"), SUB));
    if let Some(note) = note {
        l.push(s(format!("  {note}"), MUTED));
    }
    l
}

/// The layout as a row: iPadOS's used and free part, then what follows it.
fn layout_bar(layout: &Layout, ipados_gb: u32, system_gb: Option<u32>, width: usize) -> Vec<Span> {
    let cells = |gb: u32| ((gb as f32 / layout.total_gb.max(1) as f32) * width as f32).round() as usize;
    let used = cells(layout.ipados_used_gb).clamp(1, width);
    let ipados = cells(ipados_gb).clamp(used, width);
    let mut row = vec![s("▓".repeat(used), SUB), s("░".repeat(ipados - used), MUTED)];
    let rest = width - ipados;
    match system_gb {
        Some(_) => {
            let mut g = gradient(&"█".repeat(rest.max(1)));
            g.truncate(rest);
            row.extend(g);
        }
        None => row.push(s("▒".repeat(rest), TRACK)),
    }
    row
}

/// T.3c / T.3g / T.3i: the system snapshot, with the space it holds at
/// least where the engine counted it (the apps' title), before the
/// question; for one that can't go, why (no question follows).
fn snapshot_note(out: &mut Out, layout: &Layout, offer: orchard_flow::SnapshotOffer) {
    out.term.blank();
    out.heading(orchard_flow::snapshot_title(layout), None);
    let mut text = orchard_flow::snapshot_body(layout, offer);
    if offer != orchard_flow::SnapshotOffer::Kept {
        text.push_str(" It can't be brought back.");
    }
    out.para(&text);
    out.term.blank();
}

/// T.3: the storage now and after.
/// What the split's bar shows of `layout`, with what `name` may get.
fn split_view(layout: &Layout, name: &str, least: u32, most: u32) -> super::split_bar::View {
    super::split_bar::View {
        total: layout.total_gb,
        os: orchard_flow::for_device("iPadOS").to_owned(),
        os_now: layout.ipados_gb,
        os_used: layout.ipados_used_gb,
        name: name.to_owned(),
        least,
        most,
        after: layout.outside.iter().map(|p| (p.name.clone(), p.gb, shown_filesystem(&p.filesystem).to_owned())).collect(),
    }
}

/// `bar`: the size is chosen on the bar (a terminal with colours, no size
/// given): what is there is shown as a bar with a line for each part, and
/// the new split comes with the chooser. Else the two rows, now and after.
fn split_overview(out: &mut Out, layout: &Layout, gb: u32, name: &str, bar: Option<&super::split_bar::View>) {
    out.term.blank();
    out.heading("Split the storage", Some(format!("{} GB", layout.total_gb)));
    out.sub("Your apps and data stay where they are.");
    out.term.blank();
    if let Some(view) = bar {
        let lines = super::split_bar::there(view, out.term.room().unwrap_or(79));
        out.term.drawn(&lines);
        out.term.blank();
        return;
    }
    for row in now_rows(layout, name, out.term.room()) {
        out.term.line(row);
    }
    after_row(out, layout, gb, name);
    out.term.blank();
}

fn after_row(out: &mut Out, layout: &Layout, gb: u32, name: &str) {
    for row in after_rows(layout, gb, name, out.term.room()) {
        out.term.line(row);
    }
}

/// The cells of the storage's bars: as designed, the fewest beside their
/// legend, and the fewest at all (the legend under them).
const LAYOUT_BAR: usize = 40;
const LAYOUT_BAR_MIN: usize = 16;
const LAYOUT_BAR_LEAST: usize = 8;
/// The columns before the bars ("  Now    ", "  After  ").
const LAYOUT_LABEL: usize = 9;

/// What is on the storage now: "iPadOS 64 GB, 54 GB used · boot 1 GB".
fn now_legend(layout: &Layout) -> String {
    let mut note = orchard_flow::for_device(&format!("iPadOS {} GB, {} GB used", layout.ipados_gb, layout.ipados_used_gb)).to_owned();
    for p in &layout.outside {
        note.push_str(&format!(" · {} {} GB", p.name, p.gb));
    }
    note
}

/// What is on it after the split: "iPadOS 32 GB · Omarchy A 32 GB".
fn after_legend(ipados: u32, gb: u32, name: &str) -> String {
    orchard_flow::for_device(&format!("iPadOS {ipados} GB · {name} {gb} GB")).to_owned()
}

/// How the Now and After rows fit ROOM columns, the same for both so their
/// bars stay aligned: the cells of the bars, and whether the legends go
/// under them. The bars get shorter first (down to LAYOUT_BAR_MIN cells);
/// where the longer legend still doesn't fit beside them, both legends go
/// on the row below, under the bars. The After row counts with its longest
/// legend, so a row printed later for another size fits the same way.
fn storage_fit(layout: &Layout, name: &str, room: Option<usize>) -> (usize, bool) {
    let Some(room) = room else { return (LAYOUT_BAR, false) };
    let legend = text_width(&now_legend(layout)).max(text_width(&after_legend(layout.total_gb, layout.total_gb, name)));
    match room.saturating_sub(LAYOUT_LABEL + 2 + legend) {
        beside if beside >= LAYOUT_BAR_MIN => (beside.min(LAYOUT_BAR), false),
        _ => (room.saturating_sub(LAYOUT_LABEL).clamp(LAYOUT_BAR_LEAST, LAYOUT_BAR), true),
    }
}

/// A bar's row under its label, the legend beside it or on the row BELOW,
/// under the bar.
fn storage_row(label: &str, bar: Vec<Span>, legend: String, below: bool) -> Vec<Vec<Span>> {
    let mut row = vec![s(format!("{label:<LAYOUT_LABEL$}"), SUB)];
    row.extend(bar);
    match below {
        false => {
            row.push(s(format!("  {legend}"), MUTED));
            vec![row]
        }
        true => vec![row, vec![s(format!("{}{legend}", " ".repeat(LAYOUT_LABEL)), MUTED)]],
    }
}

fn now_rows(layout: &Layout, name: &str, room: Option<usize>) -> Vec<Vec<Span>> {
    let (cells, below) = storage_fit(layout, name, room);
    storage_row("  Now", layout_bar(layout, layout.ipados_gb, None, cells), now_legend(layout), below)
}

fn after_rows(layout: &Layout, gb: u32, name: &str, room: Option<usize>) -> Vec<Vec<Span>> {
    let (cells, below) = storage_fit(layout, name, room);
    let ipados = layout.total_gb.saturating_sub(gb);
    storage_row("  After", layout_bar(layout, ipados, Some(gb), cells), after_legend(ipados, gb, name), below)
}

/// A partition's file system as the lists show it: nothing for one the
/// resize engine didn't look into, which it reports as "Not inspected" (a
/// placeholder, not a file system).
fn shown_filesystem(filesystem: &str) -> &str {
    let filesystem = filesystem.trim();
    match filesystem.eq_ignore_ascii_case("not inspected") {
        true => "",
        false => filesystem,
    }
}

/// The red list of what gets erased, each partition (name, file system,
/// GB) a row: the columns as wide as their longest value needs, two
/// spaces between them, and no file system column where none is known.
fn partition_rows(parts: &[(&str, &str, u32)]) -> Vec<Vec<Span>> {
    let column = |least: usize, values: &mut dyn Iterator<Item = usize>| values.max().map_or(0, |longest| (longest + 2).max(least));
    let names = column(16, &mut parts.iter().map(|(name, _, _)| text_width(name)));
    let systems = match column(12, &mut parts.iter().map(|(_, filesystem, _)| text_width(shown_filesystem(filesystem)))) {
        // Nothing but the column's own spaces.
        12 if parts.iter().all(|(_, filesystem, _)| shown_filesystem(filesystem).is_empty()) => 0,
        systems => systems,
    };
    let cell = |text: &str, column: usize| format!("{text}{}", " ".repeat(column.saturating_sub(text_width(text))));
    parts
        .iter()
        .map(|(name, filesystem, gb)| {
            let mut row = vec![s("  ✕ ", RED), s(cell(name, names), FG)];
            if systems > 0 {
                row.push(s(cell(shown_filesystem(filesystem), systems), SUB));
            }
            row.push(s(format!("{gb} GB"), SUB));
            row
        })
        .collect()
}

/// The offer on a split there is room for: "Press y to use the whole iPad
/// instead"; anything else splits.
fn whole_ipad_asked(out: &mut Out) -> bool {
    let question = orchard_flow::for_device("  Press y to use the whole iPad instead (iPadOS is erased), or Enter to split the storage: ");
    out.term.ask(vec![s(question, FG)], false).is_some_and(|a| matches!(a.trim(), "y" | "Y" | "yes" | "Yes" | "YES"))
}

/// T.16: what using the whole iPad erases, and the consent, typed out in
/// full. Without "yes" nothing changes.
fn whole_ipad_consent(out: &mut Out, layout: &Layout) -> bool {
    out.term.blank();
    out.heading(orchard_flow::for_device("Use the whole iPad"), None);
    out.para(&orchard_flow::whole_ipad_body(layout, "orchard launch"));
    out.term.blank();
    let mut parts = vec![(orchard_flow::for_device("iPadOS"), "apfs", layout.ipados_gb)];
    parts.extend(layout.outside.iter().map(|p| (p.name.as_str(), p.filesystem.as_str(), p.gb)));
    for row in partition_rows(&parts) {
        out.term.line(row);
    }
    out.term.blank();
    let prompt = vec![s(orchard_flow::for_device("  I have a backup and want to erase iPadOS. Type "), FG), s("yes", BLUE), s(" to continue: ", FG)];
    match out.term.ask(prompt, false) {
        Some(t) if t.trim() == "yes" => {
            out.event(json!({"event": "approved", "by": "typed", "what": "erase-ipados"}));
            true
        }
        _ => {
            out.muted(orchard_flow::for_device("Not approved; iPadOS stays."));
            false
        }
    }
}

/// Erase iPadOS (8.21's button): no split; the round into DFU mode for the
/// install follows, with iBSS.
fn use_whole_ipad(send: &impl Fn(Event)) {
    send(Event::AskWholeIpad(true));
    send(Event::ApproveWholeIpad(true));
    send(Event::UseWholeIpad);
}

/// 5.23 on the terminal: the title, the model, the warning and the steps
/// into download mode, then the wait. Nothing to press: the install system
/// starts once the device is there.
fn download_steps(out: &mut Out, device: &orchard_flow::Device) {
    out.term.live(None);
    out.event(json!({"event": "needs", "action": "download-mode", "device": device.name}));
    out.term.blank();
    out.heading(orchard_flow::download_title(device), None);
    out.sub(&device.name);
    if let Some((title, body)) = orchard_flow::download_notice(device.model) {
        out.term.blank();
        out.warn(title);
        out.sub(body);
    }
    out.term.blank();
    let room = out.term.room();
    for (i, (parts, _)) in recovery::download_rows(device.model).iter().enumerate() {
        let words = step_words(parts).into_iter().map(|(t, c)| (t.replace("this window", "this"), c)).collect();
        for row in step_rows(s(format!("  {}  ", i + 1), MUTED), words, vec![], 0, room) {
            out.term.line(row);
        }
    }
    out.term.live_restart(vec![s("Waiting for it in download mode", SUB)]);
}

/// 11.8f on the terminal: the device's own system is erased after its
/// backup; the one row of what goes, and the consent typed out. Without
/// "yes" (or --yes) nothing is written.
fn whole_device_consent(out: &mut Out, device: &orchard_flow::Device, layout: &Layout, system: &str, yes: bool) -> bool {
    out.term.blank();
    out.heading("Before installing", None);
    out.para(&orchard_flow::whole_device_body(device, system));
    out.term.blank();
    out.warn(orchard_flow::whole_device_alert_title(device, layout));
    let (what, storage, gb) = orchard_flow::whole_device_row(device, layout);
    for row in partition_rows(&[(what, storage, gb)]) {
        out.term.line(row);
    }
    out.term.blank();
    if yes {
        out.event(json!({"event": "approved", "by": "--yes", "what": "whole-device"}));
        out.muted("Approved with --yes.");
        return true;
    }
    let approve = orchard_flow::WHOLE_DEVICE_APPROVE.trim_end_matches('.');
    match out.term.ask(vec![s(format!("  {approve}. Type "), FG), s("yes", BLUE), s(": ", FG)], false) {
        Some(t) if t.trim() == "yes" => {
            out.event(json!({"event": "approved", "by": "typed", "what": "whole-device"}));
            true
        }
        Some(_) => {
            out.fail("Not approved; nothing was changed");
            false
        }
        None => {
            out.event(json!({"event": "needs", "action": "input", "flag": "--yes"}));
            out.fail("Erasing needs approval: run again with --yes");
            false
        }
    }
}

/// The red list of what gets erased, and the consent.
fn erase_consent(out: &mut Out, erased: &[&orchard_flow::Partition], yes: bool, title: &str, intro: &str) -> bool {
    out.term.blank();
    out.heading(title, None);
    out.sub(intro);
    let parts: Vec<(&str, &str, u32)> = erased.iter().map(|p| (p.name.as_str(), p.filesystem.as_str(), p.gb)).collect();
    for row in partition_rows(&parts) {
        out.term.line(row);
    }
    if yes {
        out.event(json!({"event": "approved", "by": "--yes"}));
        out.muted("Approved with --yes.");
        return true;
    }
    match out.term.ask(vec![s("  I have a backup and approve these changes. Type ", FG), s("yes", BLUE), s(": ", FG)], false) {
        Some(t) if t.trim() == "yes" => true,
        Some(_) => {
            out.fail("Not approved; nothing was changed");
            false
        }
        None => {
            out.event(json!({"event": "needs", "action": "input", "flag": "--yes"}));
            out.fail("Erasing needs approval: run again with --yes");
            false
        }
    }
}

/// A Galaxy waiting in Samsung's download mode: lk2nd goes into its boot
/// partition (approved: --yes, else "yes" typed, as [`erase_consent`]), and
/// the phone restarts into lk2nd's fastboot, where the install finds it.
/// None: no such phone, or lk2nd is on it now; else how the run ended.
fn galaxy_lk2nd(global: &Global, args: &InstallArgs, out: &mut Out) -> Option<ExitCode> {
    let failed = |out: &mut Out, e: orchard_cache::Error| {
        out.fail(e.to_string());
        if let Some(hint) = &e.hint {
            out.sub(hint);
        }
        let exit = match e.code {
            orchard_cache::Code::NeedsInput => Exit::NeedsInput,
            orchard_cache::Code::Unsupported => Exit::Unsupported,
            orchard_cache::Code::Network => Exit::Network,
            _ => Exit::Failed,
        };
        Some(finish(out, exit, "loader", &e.to_string()))
    };
    let phone = match super::samsung::download_phone(global) {
        Ok(Some(phone)) => phone,
        Ok(None) => return None,
        Err(e) => return failed(out, e),
    };
    let ready = || -> orchard_cache::Result<_> {
        let data = list_executor(global)
            .ok_or_else(|| {
                orchard_cache::Error::new(orchard_cache::Code::NotFound, "no board data")
            })?
            .data()?;
        let catalog = orchard_boards::catalog::Catalog::open(&data)?;
        let board = super::samsung::board_for(&catalog, global.device.board.as_deref())?;
        let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
        let loader = super::samsung::loader(&catalog, &board)?;
        Ok((catalog, board, store, loader))
    };
    let (catalog, board, store, loader) = match ready() {
        Ok(ready) => ready,
        Err(e) => return failed(out, e),
    };
    orchard_flow::set_device_model(orchard_flow::Model::Galaxy);
    out.term.live(None);
    out.ok(format!(
        "{} at {}, in Samsung's download mode",
        board.display_name, phone.location
    ));
    let (title, body) = super::samsung::changes(loader, &board);
    out.term.blank();
    out.heading(title, None);
    out.sub(body);
    let approved = if args.yes {
        out.event(json!({"event": "approved", "by": "--yes", "what": loader.route()}));
        out.muted("Approved with --yes.");
        true
    } else {
        match out.term.ask(
            vec![
                s("  I approve this change. Type ", FG),
                s("yes", BLUE),
                s(": ", FG),
            ],
            false,
        ) {
            Some(t) if t.trim() == "yes" => {
                out.event(json!({"event": "approved", "by": "typed", "what": loader.route()}));
                true
            }
            Some(_) => {
                out.fail("Not approved; nothing was changed");
                return Some(finish(
                    out,
                    Exit::NeedsInput,
                    "not-approved",
                    &format!("{} not approved", loader.name()),
                ));
            }
            None => {
                out.event(json!({"event": "needs", "action": "input", "flag": "--yes"}));
                out.fail(format!("Putting {} on the phone needs approval: run again with --yes", loader.name()));
                false
            }
        }
    };
    if !approved {
        return Some(finish(out, Exit::NeedsInput, "needs-input", "--yes"));
    }
    // The runtime's steps are shown as they come.
    let result = {
        let cell = std::cell::RefCell::new(&mut *out);
        let shown = |m: &str| cell.borrow_mut().sub(m);
        super::samsung::image(global, &catalog, &store, &board, None, &shown)
            .and_then(|image| super::samsung::put(loader, &image, &phone, &shown))
    };
    match result {
        Ok(_) => {
            out.ok(format!("{} is on the phone", loader.name()));
            None
        }
        Err(e) => failed(out, e),
    }
}

/// The flow's state name, as the GUI's log and --json say it.
/// A button's name in the app's colours: Power (and the Apple TV's
/// Play/Pause and power cord) pink, others blue.
fn button(name: &str) -> Span {
    s(name, if matches!(name, "Power" | "Play/Pause" | "power cord" | "GND") { 0xbb9af7 } else { BLUE })
}

/// The guided run's phase, as --json names it.
fn phase_name(phase: &Phase) -> &'static str {
    match phase {
        Phase::Ready { .. } => "ready",
        Phase::GetReady => "get-ready",
        Phase::Hold => "hold",
        Phase::Restarted => "restarted",
        Phase::LetGo => "let-go",
        Phase::Waiting => "waiting",
    }
}

/// The note above the guided steps, if any (the window's
/// recovery_screen::note): the last attempt came back in recovery mode, the
/// device is restarting after one that didn't work, or why the installer
/// couldn't reach it (muted).
pub(super) fn recovery_note(run: &Run) -> Option<Span> {
    let cable = run.way() == recovery::Way::Cable;
    if run.phase == Phase::Waiting {
        let said = if cable {
            "That didn't work. Your iPad is restarting, which can take up to a minute."
        } else {
            "That didn't work. Let go of all buttons. Your iPad is restarting, which can take up to a minute."
        };
        return Some(s(orchard_flow::for_device(said), YELLOW));
    }
    let Phase::Ready { again, problem } = &run.phase else { return None };
    match problem {
        Some(why) => {
            let mut text = orchard_flow::for_device(why).to_owned();
            if let Some(first) = text.get(..1) {
                text = first.to_uppercase() + &text[1..];
            }
            Some(s(text, MUTED))
        }
        None if *again && cable => Some(s(orchard_flow::for_device("That didn't work. Your iPad is in recovery mode again. Press Enter to try again."), YELLOW)),
        None if *again => Some(s(orchard_flow::for_device("That didn't work. Your iPad is in recovery mode again. Start holding as soon as step 3 lights up."), YELLOW)),
        None => None,
    }
}

/// The lit step's countdown SECONDS into the phase: whole seconds left, and
/// how far it is (0 to 1), as in the window.
fn countdown(run: &Run, seconds: f32) -> Option<(u32, f32)> {
    recovery::countdown(run, seconds).map(|(left, progress)| (left.ceil() as u32, progress))
}

/// A run's or the power cord's step words, the buttons in their colours.
fn step_words(parts: &[recovery::Part]) -> Vec<Span> {
    parts
        .iter()
        .flat_map(|part| match *part {
            recovery::Part::Text(t) => vec![s(orchard_flow::for_device(t), FG)],
            recovery::Part::Button(b) => vec![button(b)],
            recovery::Part::Start => vec![s("Press ", FG), s("Enter", BLUE), s(" to start", FG)],
        })
        .collect()
}

/// Cells of the countdown's bar.
const COUNT_BAR: usize = 10;

/// The guided run from recovery mode into DFU mode (the window's R.1i–R.5i),
/// SECONDS into its phase: the note, the five steps with the lit one's
/// countdown, and the keys.
fn recovery_block(run: &Run, seconds: f32, room: Option<usize>) -> Vec<Vec<Span>> {
    let running = run.phase.running();
    let lit = run.row();
    let rows: Vec<(Vec<Span>, &str)> = recovery::rows(run.device.sequence)
        .into_iter()
        .map(|(parts, duration)| (step_words(&parts).into_iter().map(|(t, c)| (t.replace("this window", "this"), c)).collect(), duration.unwrap_or("")))
        .collect();
    let mut out = Vec::new();
    if let Some(note) = recovery_note(run) {
        out.push(vec![s("  ", MUTED), note]);
    }
    for (i, (parts, duration)) in rows.into_iter().enumerate() {
        let is_lit = lit == Some(i);
        // While it runs only the lit step stands out.
        let words = parts.into_iter().map(|(text, color)| (text, if running && !is_lit { MUTED } else { color })).collect();
        let tail = match countdown(run, seconds).filter(|_| is_lit) {
            Some((left, progress)) => {
                let mut tail = vec![s(format!("{left:>2} s  "), SUB)];
                tail.extend(bar((progress * COUNT_BAR as f32).round() as usize, COUNT_BAR));
                tail
            }
            None if !duration.is_empty() => vec![s(format!("{duration:>4}"), MUTED)],
            None => vec![],
        };
        // The countdown is the widest tail, whichever step it is on.
        out.extend(step_rows(s(format!("  {}  ", i + 1), if is_lit { BLUE } else { MUTED }), words, tail, "10 s  ".len() + COUNT_BAR, room));
    }
    out.push(vec![]);
    match run.phase {
        Phase::Ready { .. } => out.push(vec![s("  Having trouble? Press ", MUTED), s("t", BLUE), s(" for tips", MUTED)]),
        // Until the restart goes out, as the window's Stop.
        _ if run.stoppable() => out.push(vec![s("  Esc", BLUE), s(" Stop", MUTED)]),
        _ => {}
    }
    out
}

/// What the keys typed mean for the guided run: Enter starts it, and Esc
/// or q stops it until the restart goes out. An arrow key's Esc is not one.
fn recovery_events(phase: &Phase, typed: &[char]) -> Vec<Event> {
    let mut out = Vec::new();
    let mut phase = phase.clone();
    let mut keys = typed.iter().copied().peekable();
    while let Some(k) = keys.next() {
        match k {
            '\x1b' if matches!(keys.peek(), Some('[' | 'O')) => {
                keys.next();
                keys.next();
            }
            '\n' | '\r' if matches!(phase, Phase::Ready { .. }) => {
                out.push(Event::Continue);
                phase = Phase::GetReady;
            }
            '\x1b' | 'q' | 'Q' if matches!(phase, Phase::GetReady | Phase::Hold) => {
                out.push(Event::Cancel);
                phase = Phase::ready();
            }
            _ => {}
        }
    }
    out
}


/// The guided run on the terminal: what is shown, since when its phase
/// runs (the flow keeps no clock), and the countdown drawn last.
struct Guided {
    run: Run,
    since: Instant,
    drawn: Option<Option<(u32, usize)>>,
}

/// The live line while the device is started, and how long that takes: on
/// the ramdisk route no iPadOS starts, but Apple's restore system, which
/// takes longer.
fn starting_said(helper: Option<orchard_flow::Helper>) -> (&'static str, &'static str) {
    match helper {
        Some(orchard_flow::Helper::Ramdisk) => (orchard_flow::for_device("Starting Apple's restore system on your iPad"), "a few minutes"),
        _ => (orchard_flow::for_device("Starting your iPad"), "about a minute"),
    }
}

/// What runs on the device once the split can be chosen: iPadOS with the
/// installer's app, or on the ramdisk route (where no iPadOS runs) Apple's
/// restore system with the installer's program.
fn running_said(helper: Option<orchard_flow::Helper>) -> &'static str {
    match helper {
        Some(orchard_flow::Helper::Ramdisk) => orchard_flow::for_device("Your iPad runs Apple's restore system with the installer's program"),
        _ => orchard_flow::for_device("Your iPad is running iPadOS with the installer's app"),
    }
}

/// The build of Orchard the install tools were published with, as the run
/// says it on a terminal: the build's name for a release of
/// OrchardLinux/orchard (its URL is longer than a terminal row and says no
/// more), else FROM as it is. Off a terminal the URL is said, as --json does.
fn published_said(from: &str) -> String {
    match from.strip_prefix("https://github.com/OrchardLinux/orchard/releases/download/") {
        Some(build) if !build.is_empty() && !build.contains('/') => format!("Orchard {build}"),
        _ => from.to_owned(),
    }
}

/// How long after a first Ctrl-C a second one quits while the ramdisk
/// route resizes the storage; after it the next press is a first one again.
const RESIZE_QUIT: Duration = Duration::from_secs(5);

/// What Ctrl-C means while the ramdisk route resizes the storage.
#[derive(Debug, PartialEq, Eq)]
enum ResizeInterrupt {
    /// Nothing pressed, or the second press is still waited for.
    Wait,
    /// The first press: say what is going on, quit nothing.
    Warn,
    /// No second press came in time: the first one is forgotten.
    Forget,
    /// The second press in time.
    Quit,
}

/// PRESSES of Ctrl-C so far, the first one said at WARNED.
fn resize_interrupt(presses: usize, warned: Option<Instant>, now: Instant) -> ResizeInterrupt {
    match (presses, warned) {
        (0, _) => ResizeInterrupt::Wait,
        (1, None) => ResizeInterrupt::Warn,
        (1, Some(at)) if now.duration_since(at) >= RESIZE_QUIT => ResizeInterrupt::Forget,
        (1, Some(_)) => ResizeInterrupt::Wait,
        _ => ResizeInterrupt::Quit,
    }
}

/// The download the install waits for with the device ready, in words and
/// as --json names it. Otherwise the step would stand still (the write's
/// bar at 0%) for as long as the download takes, with nothing saying why.
pub(super) fn download_said(flow: &Flow) -> Option<(String, orchard_flow::assets::Asset)> {
    let asset = flow.downloading()?;
    Some((asset.downloading(), asset))
}

fn state_name(state: &State) -> String {
    kebab(&format!("{state:?}"))
}

/// A type's name in --json: `DfuAgain` is `dfu-again`.
fn kebab(debug: &str) -> String {
    let name: String = debug.chars().take_while(|c| c.is_alphanumeric()).collect();
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('-');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// Passes the driver's flow to the command's thread.
struct Relay(mpsc::Sender<Flow>);

impl Observer for Relay {
    fn await_ios<'a>(&self, state: &'a State) -> Option<&'a orchard_flow::Device> {
        returning_iphone(state)
    }
    fn changed(&mut self, flow: &Flow) {
        let _ = self.0.send(flow.clone());
    }
    fn problem(&mut self, message: &str) {
        orchard_cache::note!("problem: {message}");
    }
    fn quit(&mut self) {}
    // What the driver does and sees on USB, in the run log as the window
    // app's has it: a start of the install system shows there. Straight into
    // the log: while a question is open, stderr is the terminal.
    fn effect(&mut self, effect: &orchard_flow::Effect) {
        let said = match effect {
            // Not the account (it holds the password).
            orchard_flow::Effect::StartInstall(_) => "StartInstall".to_owned(),
            effect => format!("{effect:?}"),
        };
        orchard_cache::note!("{} effect: {said}", orchard_runtime::install::stamp());
    }
    fn usb(&mut self, event: &Event) {
        orchard_cache::note!("{} usb: {event:?}", orchard_runtime::install::stamp());
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(app: App, global: &Global, index: Option<String>, system: Option<(String, Option<orchard_flow::Channel>)>, boot: Option<&str>, busy_cpu: bool, m1n1: Option<&Path>, platform: Option<Platform>, install_tools: Option<(bool, Receipt)>, disk: Option<DiskFile>, demo: bool, flow_options: orchard_flow::Options) -> Result<(driver::Handle, Receiver<Flow>), String> {
    start_with(driver_options(app, global, index, system, boot, busy_cpu, m1n1, platform, install_tools, disk, flow_options), demo)
}

/// What a driver starts with, from the command line.
#[allow(clippy::too_many_arguments)]
pub(super) fn driver_options(app: App, global: &Global, index: Option<String>, system: Option<(String, Option<orchard_flow::Channel>)>, boot: Option<&str>, busy_cpu: bool, m1n1: Option<&Path>, platform: Option<Platform>, install_tools: Option<(bool, Receipt)>, disk: Option<DiskFile>, flow_options: orchard_flow::Options) -> Options {
    if busy_cpu {
        orchard_runtime::flags::set_busy_cpu();
    }
    let mut options = Options::new(app);
    // An orchard given (--orchard, ORCHARD_VERSION) holds from the start: a
    // system's channel doesn't replace it.
    options.orchard_pinned = flow_options.orchard != orchard_flow::Orchard::default() || std::env::var_os("ORCHARD_VERSION").is_some();
    options.flow_options = flow_options;
    options.index = index.filter(|i| !i.is_empty());
    if let Some((id, channel)) = system {
        options.system = Some(id);
        options.channel = channel;
    }
    options.boot = boot.map(str::to_owned);
    options.m1n1 = m1n1.map(Path::to_owned);
    options.platform = platform;
    options.install_tools = install_tools;
    options.disk_file = disk;
    // The board data and cache the person names, as every other command.
    options.data = global.data.clone();
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    // --ecid, --location, --device: the one device this run is for.
    let device = &global.device;
    if device.ecid.is_some() || device.location.is_some() || device.board.is_some() {
        options.only = Some(orchard_runtime::Only { ecid: device.ecid.clone(), location: device.location.clone(), board: device.board.clone() });
    }
    options.live = true;
    options
}

pub(super) fn start_with(options: Options, demo: bool) -> Result<(driver::Handle, Receiver<Flow>), String> {
    let (tx, rx) = mpsc::channel();
    // Its system is named, and its release is read from the executor as
    // soon as the driver runs: orchard's list comes first (start_named).
    let started = if demo { driver::start_demo(options, Relay(tx)) } else { driver::start_named(options, Relay(tx)) };
    started.map(|h| (h, rx)).map_err(|e| e.to_string())
}

/// Ends the run: the last event and the exit status.
fn finish(out: &mut Out, exit: Exit, code: &str, message: &str) -> ExitCode {
    out.term.live(None);
    out.term.keys(false);
    if !matches!(exit, Exit::Done) {
        // As it is named now: the run log takes the device's board into its name.
        let log = orchard_cache::runlog::path().map(|p| p.display().to_string()).or_else(|| out.term.log_path.as_ref().map(|p| p.display().to_string()));
        out.event(json!({"event": "error", "code": code, "message": message, "exit": exit as u8, "log": log}));
        if let Some(log) = log {
            out.muted(format!("Log: {log}"));
        }
    }
    ExitCode::from(exit as u8)
}

// InstallFailed comes from the install-system worker, after the install USB device appeared.
pub(super) fn returning_iphone(state: &State) -> Option<&orchard_flow::Device> {
    match state {
        State::InstallFailed { device } if device.board == "n42" => Some(device),
        _ => None,
    }
}

pub(super) const PARTLY_WRITTEN: &str = "iOS and its data are untouched. The Linux partition is only partly written.";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IosReturn { Waiting, Back, StillAway }

impl IosReturn {
    fn step(self) -> (&'static str, &'static str) {
        match self {
            Self::Waiting => ("waiting-for-ios", "The iPhone saves its flash state and restarts into iOS by itself (about 2 minutes). Run the install again when it is back in iOS."),
            Self::Back => ("back-in-ios", "The iPhone is back in iOS."),
            Self::StillAway => ("still-away", "The iPhone has not appeared in iOS."),
        }
    }

    fn say(self, out: &mut Out) {
        let (phase, message) = self.step();
        out.sub(message);
        out.event(json!({"event": "recovery", "phase": phase, "message": message}));
    }
}

pub(super) fn wait_for_ios(rx: &Receiver<Flow>, id: &orchard_flow::DeviceId, limit: Option<Duration>) -> IosReturn {
    let start = Instant::now();
    loop {
        // Keep Ctrl-C responsive even for --wait 0.
        let tick = Duration::from_millis(100);
        let remaining = limit.map_or(tick, |d| d.saturating_sub(start.elapsed()).min(tick));
        if remaining.is_zero() || INTERRUPTS.load(Ordering::SeqCst) > 0 {
            return IosReturn::StillAway;
        }
        match rx.recv_timeout(remaining) {
            Ok(flow) if matches!(flow.at, Some((ref at, UsbMode::Normal)) if at == id) => return IosReturn::Back,
            Err(RecvTimeoutError::Disconnected) => return IosReturn::StillAway,
            _ => {}
        }
    }
}

/// An asset that failed for good (after the runtime's own retries), if any:
/// the words the windows say for it, the error itself, and how to end. Only
/// a network failure is a download problem.
pub(super) fn failed_asset(flow: &Flow) -> Option<(String, String, Exit, &'static str)> {
    let (asset, cause, why) = flow.assets.failed()?;
    let (title, text) = cause.copy(&asset.what());
    let (exit, code) = match cause {
        orchard_flow::Cause::Network => (Exit::Network, "download"),
        orchard_flow::Cause::Data | orchard_flow::Cause::Other => (Exit::Failed, "prepare"),
    };
    Some((format!("{title}. {text}"), format!("{asset:?}: {why}"), exit, code))
}

/// Waiting for DFU mode. The steps show once USB has had a moment to report
/// a device that is in DFU mode already.
struct Waiting {
    since: Instant,
    shown: bool,
    sequence: Option<Sequence>,
    /// The connected device, and its mode, whose own steps are showing.
    seen: Option<(String, UsbMode, bool)>,
    /// The steps are for `orchard dfu enter` on Orchard Linux, not the guided
    /// run: `--wait` ends here, not at "Waiting for iPadOS".
    dfu: bool,
}

/// The app's three tabs (1.1): which buttons the device has.
const TABS: [(Sequence, &str); 3] = [
    (Sequence::HomePower, "Home button"),
    (Sequence::VolumeSequence, "No Home button"),
    (Sequence::VolumeDownSide, "iPhone 7 and 7 Plus"),
];

/// The steps for a device nobody has seen yet, under the tabs: ← and →
/// change the tab, and the steps are drawn again where they are.
fn tabbed_steps(out: &mut Out, waiting: &mut Waiting, sequence: Sequence, wait: u64) {
    let list = steps(sequence);
    out.event(json!({"event": "needs", "action": "dfu", "device": null, "steps": list.iter().map(|(p, d)| format!("{}{}", plain(p), if d.is_empty() { String::new() } else { format!(" ({d})") })).collect::<Vec<_>>(), "wait_s": wait}));
    out.term.live(None);
    // Another tab takes the place of the last, unless something was said since.
    if !out.term.take_block() {
        out.term.blank();
    }
    out.term.begin_block();
    out.heading("Put your device in DFU mode", None);
    for tabs in tab_rows(sequence, out.term.room()) {
        out.term.line(tabs);
    }
    out.term.blank();
    let room = out.term.room();
    let widest = list.iter().map(|(_, duration)| text_width(duration)).max().unwrap_or(0);
    for (i, (parts, duration)) in list.iter().enumerate() {
        let tail = if duration.is_empty() { vec![] } else { vec![s(*duration, MUTED)] };
        for row in step_rows(s(format!("  {}  ", i + 1), MUTED), parts.clone(), tail, widest, room) {
            out.term.line(row);
        }
    }
    if sequence == Sequence::HomePower {
        out.muted("iPhone 8 and later use the No Home button steps.");
    }
    out.term.blank();
    out.term.line(vec![s("  ← →", BLUE), s(" other buttons · ", MUTED), s("t", BLUE), s(" tips", MUTED)]);
    out.term.end_block();
    waiting.sequence = Some(sequence);
    out.term.live_restart(vec![s("Waiting for a device in DFU mode", SUB)]);
    out.term.keys(true);
}

impl Waiting {
    fn new() -> Waiting {
        Waiting { since: Instant::now(), shown: false, sequence: None, seen: None, dfu: false }
    }
}

/// A device is connected, but in another mode than DFU (the app's 1.2): its
/// name, the mode it is in, and the steps for its own buttons.
/// How a found device is: "in DFU mode", "running iPadOS".
fn found_in(mode: UsbMode) -> &'static str {
    match mode {
        UsbMode::Dfu => orchard_flow::for_device("in DFU mode"),
        UsbMode::PwnedDfu => orchard_flow::for_device("in pwned DFU mode"),
        UsbMode::Recovery => "in recovery mode",
        UsbMode::Install | UsbMode::Installed => "running Linux",
        UsbMode::Pongo | UsbMode::M1n1 => "in a loader",
        _ => orchard_flow::for_device("running iPadOS"),
    }
}


/// Keys while waiting (T.1): ← and → change the tab (n, 7 and h name one),
/// t shows the tips. With a device connected the steps are its own.
/// While the guided run from recovery mode shows, the tabs stay away.
fn waiting_keys(out: &mut Out, waiting: &mut Waiting, wait: u64, typed: &[char], guided: bool) {
    let at = |sequence: Option<Sequence>| TABS.iter().position(|(tab, _)| Some(*tab) == sequence).unwrap_or(0);
    let mut keys = typed.iter().copied().peekable();
    while let Some(k) = keys.next() {
        let sequence = match k {
            // An arrow key: Esc, [ or O, and its letter.
            '\x1b' if matches!(keys.peek(), Some('[' | 'O')) => {
                keys.next();
                match keys.next() {
                    Some('C') => Some(TABS[(at(waiting.sequence) + 1) % TABS.len()].0),
                    Some('D') => Some(TABS[(at(waiting.sequence) + TABS.len() - 1) % TABS.len()].0),
                    _ => None,
                }
            }
            'n' | 'N' => Some(Sequence::VolumeSequence),
            '7' => Some(Sequence::VolumeDownSide),
            'h' | 'H' => Some(Sequence::HomePower),
            't' | 'T' => {
                out.term.blank();
                out.heading("Having trouble?", None);
                for (i, (head, body)) in TIPS.iter().enumerate() {
                    out.term.line(vec![s(format!("  {}  ", i + 1), MUTED), s(*head, FG)]);
                    out.muted(format!("   {body}"));
                }
                None
            }
            _ => None,
        };
        // The tabs are for a device nobody has seen; a connected one has its steps.
        if guided || waiting.seen.is_some() || !waiting.shown {
            continue;
        }
        if let Some(seq) = sequence.filter(|q| Some(*q) != waiting.sequence) {
            tabbed_steps(out, waiting, seq, wait);
        }
    }
}

/// While nothing changes: the steps after a moment, the --wait limit.
fn idle(out: &mut Out, last: &str, waiting: &mut Waiting, wait: u64, download: Option<&str>, restarting: Option<&orchard_flow::Device>) -> Option<ExitCode> {
    // The run restarts the device itself: it comes back by itself (a stick
    // whose eMMC doesn't start, in its download mode), or by its steps.
    if let Some(device) = restarting.filter(|_| last == "connect" && !waiting.shown) {
        waiting.shown = true;
        out.term.live(None);
        out.event(json!({"event": "restarting", "device": device.name}));
        out.term.blank();
        out.heading(format!("Restarting your {}", orchard_flow::model_word(device.model)), None);
        if let Some(question) = download.filter(|_| out.term.tty) {
            out.term.line(vec![s(format!("  {question} Press "), MUTED), s("f", BLUE), s(" for its steps", MUTED)]);
            out.term.keys(true);
        }
        let waiting_for = if device.model.download_mode() { "Waiting for it in download mode" } else { "Waiting for the device" };
        out.term.live_restart(vec![s(waiting_for, SUB)]);
    }
    // Nothing connected: "Connect your device", once USB has had a moment.
    if last == "connect" && !waiting.shown && waiting.since.elapsed() > Duration::from_millis(1500) {
        waiting.shown = true;
        out.term.live(None);
        out.event(json!({"event": "needs", "action": "connect"}));
        out.term.blank();
        out.heading("Connect your device", None);
        out.sub("Plug your iPad or iPhone into this computer with a USB cable. Then unlock it and tap Trust.");
        // 1.2's link: a device USB doesn't show before it is in download mode.
        if let Some(question) = download.filter(|_| out.term.tty) {
            out.term.blank();
            out.term.line(vec![s(format!("  {question} Press "), MUTED), s("f", BLUE), s(" for its steps", MUTED)]);
            out.term.keys(true);
        }
        out.term.live_restart(vec![s("Looking for a device", SUB)]);
    }
    if wait > 0 && waiting.shown && waiting.since.elapsed() > Duration::from_secs(wait) {
        if waiting.dfu && last == "found" {
            out.fail("No device showed up in DFU mode in time");
            return Some(finish(out, Exit::NoDevice, "timeout", "no device in DFU mode"));
        }
        if last == "connect" {
            out.fail("No device showed up in time");
            return Some(finish(out, Exit::NoDevice, "timeout", "no device"));
        }
        if last == "dfu-again" {
            out.fail("No device showed up in DFU mode in time");
            return Some(finish(out, Exit::NoDevice, "timeout", "no device in DFU mode"));
        }
    }
    None
}

/// What the installer's and the launcher's loops share for each new flow: a
/// failed download, other devices on USB, the step's first sighting, the
/// stalled start, several devices in DFU and waiting for DFU mode.
struct Shared {
    app: App,
    /// The step shown last (its state name).
    last: String,
    waiting: Waiting,
    stalled: bool,
    /// The program last said to be using the device.
    used: Option<String>,
    /// The usbmuxd problem last said, so each change is said once.
    usbmuxd: Option<orchard_flow::Usbmuxd>,
    /// Its start's state last said.
    usbmuxd_fix: Option<orchard_flow::UsbmuxdFix>,
    /// Its notice, as it stands on the terminal.
    used_notice: UsedNotice,
    /// The devices last listed for "More than one device connected".
    others_said: Vec<orchard_flow::Other>,
    /// The exploit's attempt and palera1n's stage last shown.
    attempt_said: u32,
    stage_said: Option<&'static str>,
    /// --wait, for what is asked of the person.
    wait: u64,
    /// The run is for one named device: how it was named ("--ecid 5f6e…").
    named: Option<String>,
    /// The device the run restarts itself (Flow::restarting), for Connect.
    restarting: Option<orchard_flow::Device>,
    /// The guided run from recovery mode, while it shows.
    guided: Option<Guided>,
    /// The guided run went away with this flow: the DFU steps show again.
    guide_ended: bool,
    /// The guided run's phase last reported (--json).
    phase_said: Option<Phase>,
    /// The step offers `r`: start over, try again, install the app again.
    retry_key: bool,
    /// "…hasn't answered yet" was said for this restart.
    slow_said: bool,
    /// "…isn't responding" was said while nothing is found.
    unresponsive_said: bool,
    /// "Unlock … and tap Trust" and "Restart … normally first" were said
    /// for this DFU round.
    trust_said: bool,
    stuck_said: bool,
    /// What was said of the way into kDFU from the device's own iOS.
    kdfu: KdfuSaid,
    /// The round waits for Start (the device runs iOS or Orchard Linux),
    /// and it was offered: Enter, or --yes once.
    start_said: bool,
    /// Enter sends Start: the restart into recovery mode.
    start_key: bool,
    /// --yes: Start is pressed once per round, without asking.
    yes: bool,
    /// Events to send with the next keys (Start pressed by --yes).
    pending: Vec<Event>,
    /// Connect's other way in (the installer's): a board USB shows only in
    /// download mode, and its question ("Installing on a Fire TV Stick?");
    /// f opens its steps.
    download: Option<(String, String)>,
}

/// How long a program must have let go of the connected device before its
/// notice is said again when it has it again.
const USED_AGAIN: Duration = Duration::from_secs(10);

/// "X is using your iPad", once on the terminal per program: the flow
/// forgets the program whenever the device leaves USB for a moment (every
/// change of mode on the way into DFU mode) and finds it again a moment
/// after the device is back, which said the same notice over and over. It
/// is said again for another program, and for the same one only after the
/// device was there without it for USED_AGAIN: it went away and came back.
#[derive(Default)]
pub(super) struct UsedNotice {
    said: Option<String>,
    /// Since when the device is connected with no program using it.
    free_since: Option<Instant>,
}

impl UsedNotice {
    /// Whether to say now that PROGRAM is using the device; CONNECTED:
    /// the device is on USB (off it nobody can tell who would use it).
    pub(super) fn say(&mut self, program: Option<&str>, connected: bool, now: Instant) -> bool {
        let Some(name) = program else {
            match connected {
                true => self.free_since = self.free_since.or(Some(now)),
                false => self.free_since = None,
            }
            return false;
        };
        let let_go = self.free_since.take().is_some_and(|since| now.duration_since(since) >= USED_AGAIN);
        if self.said.as_deref() == Some(name) && !let_go {
            return false;
        }
        self.said = Some(name.to_owned());
        true
    }
}

/// The way into kDFU from the device's own iOS, as shown so far.
#[derive(Default)]
struct KdfuSaid {
    problem: Option<String>,
    left: bool,
    /// "Waiting for iOS's SSH server" was said for this try.
    ssh_wait: bool,
    /// How often iOS's root password was asked this run.
    asked: u32,
}

enum Next {
    /// Nothing else to do for this flow (the other devices are listed).
    Skip,
    Exit(ExitCode),
    /// Go on with the step; `first` when it shows for the first time.
    Go { first: bool },
}

impl Shared {
    fn new(app: App, wait: u64, global: &Global) -> Shared {
        let named = match (&global.device.ecid, &global.device.location, &global.device.board) {
            (Some(ecid), _, _) => Some(format!("--ecid {ecid}")),
            (None, Some(location), _) => Some(format!("--location {location}")),
            (None, None, Some(board)) => Some(format!("--device {board}")),
            (None, None, None) => None,
        };
        Shared { named, restarting: None, app, last: String::new(), waiting: Waiting::new(), stalled: false, used: None, usbmuxd: None, usbmuxd_fix: None, used_notice: UsedNotice::default(), others_said: Vec::new(), attempt_said: 1, stage_said: None, wait, guided: None, guide_ended: false, phase_said: None, retry_key: false, slow_said: false, unresponsive_said: false, trust_said: false, stuck_said: false, kdfu: KdfuSaid::default(), start_said: false, start_key: false, yes: false, pending: Vec::new(), download: None }
    }

    /// The keys typed since the last call: the guided run's (returned as
    /// the flow's events), the tabs and the tips.
    fn keys(&mut self, out: &mut Out) -> Vec<Event> {
        let mut typed = Vec::new();
        while let Some(k) = out.term.key() {
            typed.push(k);
        }
        waiting_keys(out, &mut self.waiting, self.wait, &typed, self.guided.is_some());
        let mut events = std::mem::take(&mut self.pending);
        events.extend(self.guided.as_ref().map(|g| recovery_events(&g.run.phase, &typed)).unwrap_or_default());
        events.extend(self.start_typed(&typed));
        // The key stays until the step changes: a try the flow doesn't
        // take (the device is off the cable) can be made again.
        if self.retry_key && typed.iter().any(|k| matches!(k, 'r' | 'R')) {
            events.push(Event::Retry);
        }
        // u starts usbmuxd while its notice stands.
        if self.usbmuxd.is_some() && typed.iter().any(|k| matches!(k, 'u' | 'U')) {
            events.push(Event::FixUsbmuxd);
        }
        // f: the steps into download mode, from Connect.
        if let Some((board, _)) = self.download.as_ref().filter(|_| self.last == "connect") {
            if typed.iter().any(|k| matches!(k, 'f' | 'F')) {
                events.push(Event::DownloadSteps(board.clone()));
            }
        }
        events
    }

    /// Shows the guided run RUN, or what changed of it; HEADER comes first
    /// when the run is new on the terminal.
    fn guide(&mut self, out: &mut Out, run: &Run, header: impl FnOnce(&mut Out)) {
        let known = self.guided.as_ref().filter(|g| g.run.device.id == run.device.id);
        if known.is_some_and(|g| g.run == *run) {
            return;
        }
        let since = match known {
            Some(g) if std::mem::discriminant(&g.run.phase) == std::mem::discriminant(&run.phase) => g.since,
            _ => Instant::now(),
        };
        if known.is_none() {
            header(out);
        }
        self.guided = Some(Guided { run: run.clone(), since, drawn: None });
        // The countdown is the lit step's; no line under the steps then.
        out.term.live(None);
        self.draw_guided(out);
        // DFU mode by hand still counts while nothing runs.
        if matches!(run.phase, Phase::Ready { .. }) {
            out.term.live_restart(vec![s("Waiting for it in DFU mode", SUB)]);
        }
        out.term.keys(true);
    }

    /// Draws the guided run where it stands when its countdown moved.
    fn draw_guided(&mut self, out: &mut Out) {
        let Some(g) = self.guided.as_mut() else { return };
        let seconds = g.since.elapsed().as_secs_f32();
        let now = countdown(&g.run, seconds).map(|(left, progress)| (left, (progress * COUNT_BAR as f32).round() as usize));
        if g.drawn == Some(now) {
            return;
        }
        g.drawn = Some(now);
        let lines = recovery_block(&g.run, seconds, out.term.room());
        if !out.term.take_block() {
            out.term.blank();
        }
        out.term.begin_block();
        for l in lines {
            out.term.line(l);
        }
        out.term.end_block();
    }

    /// Between flows: the lit step's countdown.
    fn tick(&mut self, out: &mut Out) {
        self.draw_guided(out);
    }

    /// "Unplug the ones you don't want to install on." and the launcher's own.
    fn unplug_hint(&self) -> &'static str {
        match self.app {
            App::Installer => "Unplug the ones you don't want to install on.",
            App::Launcher => "Unplug the ones you don't want to start.",
        }
    }

    /// "Starting your iPad", with the exploit's attempt and palera1n's stage,
    /// while the device is being started (both apps).
    fn starting(&mut self, out: &mut Out, flow: &Flow, first: bool) {
        let (starting, takes) = starting_said(flow.helper());
        if first {
            out.term.live_restart(vec![s(starting, FG), s(format!("  {takes}"), MUTED)]);
        }
        if flow.start_attempt > self.attempt_said {
            self.attempt_said = flow.start_attempt;
            out.event(json!({"event": "retry", "reason": "exploit", "attempt": flow.start_attempt}));
        }
        // The stage from palera1n's log, beside the attempt.
        let stage = orchard_flow::start_stage(&flow.start_log);
        if stage != self.stage_said || first {
            if stage != self.stage_said {
                if let Some(st) = stage {
                    out.event(json!({"event": "stage", "stage": st, "attempt": flow.start_attempt.max(1)}));
                }
            }
            self.stage_said = stage;
            let mut l = vec![s(starting, FG)];
            if flow.start_attempt > 1 {
                l.push(s(format!("  attempt {}", flow.start_attempt), MUTED));
            }
            l.push(s(stage.map(|st| format!("  {}", orchard_flow::for_device(st))).unwrap_or_else(|| format!("  {takes}")), MUTED));
            out.term.live(Some(l));
        }
    }

    /// kDFU from the device's own iOS (kloader): the steps, what went wrong
    /// and iOS's root password. Some: the run ends.
    fn kdfu(&mut self, out: &mut Out, state: &State, log: &[String], first: bool, send: &dyn Fn(Event)) -> Option<ExitCode> {
        match state {
            State::EnteringKdfu { left, problem, .. } => {
                if first || (problem.is_none() && self.kdfu.problem.is_some()) {
                    self.kdfu = KdfuSaid { asked: self.kdfu.asked, ..KdfuSaid::default() };
                    out.term.live(None);
                    out.event(json!({"event": "kdfu", "step": "start"}));
                    if first {
                        out.sub(orchard_flow::for_device("Your iPad runs iPadOS: the installer takes it into kDFU mode from there, with kloader over SSH."));
                    }
                    out.term.live_restart(vec![s("Starting kloader", SUB)]);
                }
                // iOS just started: its SSH server is waited for, and that shows.
                let ssh_wait = orchard_runtime::kloader::SSH_WAITING;
                if !*left && problem.is_none() && !self.kdfu.ssh_wait && log.last().is_some_and(|l| l == ssh_wait) {
                    self.kdfu.ssh_wait = true;
                    out.term.live(None);
                    out.event(json!({"event": "kdfu", "step": "ssh-wait"}));
                    out.sub(ssh_wait);
                    out.term.live_restart(vec![s("Waiting for iOS's SSH server", SUB)]);
                }
                if *left && problem.is_none() && !self.kdfu.left {
                    self.kdfu.left = true;
                    out.term.live(None);
                    out.event(json!({"event": "kdfu", "step": "left"}));
                    out.ok(orchard_flow::for_device("It left iPadOS"));
                    out.term.live_restart(vec![s("Waiting for it in kDFU mode (up to 10 minutes)", SUB)]);
                }
                if let Some(problem) = problem.as_ref().filter(|p| self.kdfu.problem.as_ref() != Some(*p)) {
                    self.kdfu.problem = Some(problem.clone());
                    out.term.live(None);
                    out.event(json!({"event": "kdfu", "step": "failed", "reason": problem}));
                    out.fail("It didn't get into kDFU mode");
                    out.sub(problem);
                    if !out.term.tty {
                        return Some(finish(out, Exit::Failed, "kdfu", problem));
                    }
                    self.offer_retry(out, orchard_flow::for_device("try again, with the iPad in iPadOS"));
                }
            }
            State::KdfuPassword { problem, .. } if first => {
                out.term.live(None);
                if let Some(problem) = problem {
                    out.warn(problem);
                }
                self.kdfu.asked += 1;
                let typed = if self.kdfu.asked <= 3 && out.term.tty {
                    out.sub("iOS's root password signs in over the cable. Neither a key nor alpine (iOS's default) did.");
                    out.term.ask(vec![s(format!("  {:<19}", "Root password"), SUB)], true).filter(|p| !p.is_empty())
                } else {
                    None
                };
                let Some(password) = typed else {
                    out.event(json!({"event": "needs", "action": "input", "flag": "--ios-password-file"}));
                    out.fail("iOS turned down its default root password (alpine) and no key signs in. Run again with --ios-password-file FILE (or - for stdin), or add Orchard's key to root's authorized_keys");
                    return Some(finish(out, Exit::NeedsInput, "needs-input", "--ios-password-file"));
                };
                send(Event::EditIosPassword(password.into()));
                send(Event::Continue);
            }
            _ => {}
        }
        None
    }

    /// `r` does what the window's button does here; said only on a terminal.
    fn offer_retry(&mut self, out: &mut Out, what: &str) {
        if out.term.tty {
            out.term.line(vec![s("  Press ", MUTED), s("r", BLUE), s(format!(" to {what}"), MUTED)]);
            self.retry_key = true;
            out.term.keys(true);
        }
    }

    /// The restart out of recovery mode into iPadOS, which the installer
    /// started.
    fn restarting(&mut self, out: &mut Out, slow: bool, first: bool) {
        if first {
            self.slow_said = false;
            out.term.live(None);
            out.sub(orchard_flow::for_device("Leave it connected and unlock your iPad when the Lock Screen appears."));
            out.term.live_restart(vec![s(orchard_flow::for_device("Starting your iPad"), FG), s("  about a minute", MUTED)]);
        }
        if slow && !self.slow_said {
            self.slow_said = true;
            if orchard_flow::device_locks() {
                out.event(json!({"event": "needs", "action": "unlock"}));
            }
            out.warn(orchard_flow::for_device("Your iPad hasn't answered yet. If it shows the Lock Screen or Home Screen and nothing happens, start over."));
            self.offer_retry(out, "start over");
        }
    }

    /// DFU mode again (3.1), saying why; `name` is the system's name.
    /// In recovery mode the guided run takes the steps' place.
    fn dfu_again(&mut self, out: &mut Out, flow: &Flow, device: &orchard_flow::Device, why: Again, name: &str, wait: u64, first: bool) {
        let run = flow.state.recovery().filter(|_| out.term.tty).cloned();
        let seen = match &flow.state {
            State::DfuAgain { seen, .. } => *seen,
            _ => None,
        };
        if first {
            self.trust_said = false;
            self.stuck_said = false;
            self.start_said = false;
        }
        // Running iOS (or Orchard Linux), the round waits for Start: nothing
        // restarts it into recovery mode before, also not the command that
        // was run. DFU mode by hand is taken meanwhile.
        let awaits = matches!(&flow.state, State::DfuAgain { awaits_start: true, .. });
        // Nothing restarts it in this round: the buttons' steps.
        let by_hand = matches!(&flow.state, State::DfuAgain { by_hand: true, .. });
        let pressed = !awaits && self.start_said;
        if !awaits {
            self.start_said = false;
            self.start_key = false;
        }
        // Orchard Linux (`orchard dfu enter`): Orchard restarts it into
        // recovery mode. Where that didn't work nothing changed on it, and
        // the buttons restart it straight into DFU mode.
        let from_linux = seen == Some(UsbMode::Installed);
        if let Some(problem) = flow.enter_problem.as_deref().filter(|_| from_linux && !self.trust_said) {
            self.trust_said = true;
            out.term.live(None);
            out.event(json!({"event": "needs", "action": "buttons", "device": device.name, "why": problem}));
            out.warn(format!("Orchard couldn't restart it into recovery mode: {problem}"));
            dfu_block(
                out,
                orchard_flow::for_device("Put your iPad in DFU mode"),
                Some("Linux can't enter DFU mode by itself; the buttons do the restart."),
                device.sequence,
                Some(&device.name),
                wait,
            );
            self.waiting = Waiting { since: Instant::now(), shown: true, sequence: Some(device.sequence), seen: None, dfu: true };
            // Enter tries again; --yes doesn't, the buttons do.
            if awaits {
                self.offer_start(out, device, false);
            }
            return;
        }
        // tvOS couldn't be reached (an Apple TV 4K): the power cord out and
        // back in, the cable connected (the window's 5.22).
        if flow.power_cord && run.is_none() && matches!(seen, None | Some(UsbMode::Normal)) && !self.trust_said {
            self.trust_said = true;
            out.term.live(None);
            out.event(json!({"event": "needs", "action": "power-cord", "device": device.name, "why": flow.enter_problem}));
            dfu_block(out, orchard_flow::for_device("Put your iPad in DFU mode"), None, Sequence::Cable, Some(&device.name), wait);
            self.waiting = Waiting { since: Instant::now(), shown: true, sequence: Some(device.sequence), seen: None, dfu: false };
            return;
        }
        // Locked, or not trusted yet: the installer keeps asking meanwhile.
        // An Apple TV has no Lock Screen to unlock: nothing to say.
        if flow.enter_problem.is_some() && !from_linux && !self.trust_said && orchard_flow::device_locks() {
            self.trust_said = true;
            out.event(json!({"event": "needs", "action": "unlock"}));
            out.warn(orchard_flow::for_device("Unlock your iPad and tap Trust, so the installer can restart it."));
        }
        // Where the installer can't restart the device, the person does.
        if run.is_none() && !from_linux && seen.is_some_and(orchard_flow::rules::user_restarts) && !self.stuck_said {
            self.stuck_said = true;
            let steps = orchard_flow::restart_steps(device.sequence);
            out.event(json!({"event": "needs", "action": "restart", "device": device.name, "steps": steps}));
            out.warn(orchard_flow::for_device(&format!("Restart your iPad normally first: {steps}. The installer goes on by itself.")));
        }
        // On a Mac the Finder offers to update or restore a device in
        // recovery mode.
        if first && cfg!(target_os = "macos") && seen != Some(UsbMode::Dfu) {
            out.warn(orchard_flow::for_device("Your Mac may ask to update or restore your iPad. Click Cancel there."));
        }
        // Its heading shows once, and again when the guided run is over or
        // the round waits for Start again.
        let offer = awaits && !self.start_said;
        if !first && !self.guide_ended && !offer {
            if let Some(run) = &run {
                self.guide(out, run, |_| {});
            } else if pressed && matches!(seen, Some(UsbMode::Normal | UsbMode::Installed)) {
                out.term.live_restart(vec![s(orchard_flow::for_device("Restarting your iPad into recovery mode"), SUB)]);
            }
            return;
        }
        out.term.live(None);
        if matches!(why, Again::Retry | Again::RetryPrepare) {
            out.event(json!({"event": "retry", "reason": "start-failed"}));
        }
        let (title, sub): (String, String) = match why {
            Again::Install if self.app == App::Launcher => (
                orchard_flow::for_device("Put your iPad in DFU mode").to_owned(),
                orchard_flow::for_device("Orchard then starts the system installed on your iPad.").to_owned(),
            ),
            Again::Install => (
                orchard_flow::for_device("Put your iPad in DFU mode").to_owned(),
                orchard_flow::for_device(&format!("The installer then starts your iPad and installs {name}.")).to_owned(),
            ),
            Again::Retry | Again::RetryPrepare => (
                orchard_flow::for_device("Starting your iPad didn't work").to_owned(),
                format!("Put it in DFU mode again. {} then tries again.", orchard_flow::app_name(self.app)),
            ),
            Again::Split | Again::Prepare => (
                orchard_flow::for_device("Put your iPad in DFU mode").to_owned(),
                orchard_flow::for_device(&format!("The installer then starts your iPad to split the storage between iPadOS and {name}.")).to_owned(),
            ),
            // T.15: the warning above said what happened and what follows.
            Again::CheckSplit if flow.resume.is_some() => (orchard_flow::for_device("Put your iPad in DFU mode").to_owned(), String::new()),
            Again::CheckSplit => (
                orchard_flow::for_device("Put your iPad in DFU mode").to_owned(),
                orchard_flow::for_device("Your iPad restarted while the storage was being split. In DFU mode the installer can check it.").to_owned(),
            ),
        };
        if let Some(p) = flow.start_problem.as_deref().filter(|_| matches!(why, Again::Retry | Again::RetryPrepare)) {
            out.muted(orchard_flow::for_device(p));
        }
        self.attempt_said = 1;
        self.stage_said = None;
        match run {
            Some(run) => {
                self.guided = None;
                self.guide(out, &run, |out| {
                    out.term.blank();
                    out.heading(title, None);
                    if !sub.is_empty() {
                        out.sub(sub);
                    }
                });
            }
            // Running iOS (or Orchard Linux): the steps, and Enter restarts
            // it into recovery mode, where the guided run takes over.
            None if awaits => {
                dfu_block(out, &title, Some(sub.as_str()).filter(|s| !s.is_empty()), device.sequence, Some(&device.name), wait);
                self.offer_start(out, device, flow.enter_problem.is_none());
            }
            // In a terminal the installer restarts it into recovery mode,
            // where the guided run takes over: nothing to do by hand yet.
            None if out.term.tty && seen != Some(UsbMode::Dfu) && !self.guide_ended && !by_hand => {
                out.term.blank();
                out.heading(title, None);
                if !sub.is_empty() {
                    out.sub(sub);
                }
                out.term.live_restart(vec![s(orchard_flow::for_device("Restarting your iPad into recovery mode"), SUB)]);
            }
            None => dfu_block(out, &title, Some(sub.as_str()).filter(|s| !s.is_empty()), device.sequence, Some(&device.name), wait),
        }
        self.waiting = Waiting { since: Instant::now(), shown: true, sequence: Some(device.sequence), seen: None, dfu: false };
    }

    /// Enter typed while the round waits for Start: Start, once, until the
    /// round waits for it again.
    fn start_typed(&mut self, typed: &[char]) -> Option<Event> {
        let enter = typed.iter().any(|k| matches!(k, '\n' | '\r'));
        (enter && std::mem::take(&mut self.start_key)).then_some(Event::Continue)
    }

    /// Start on the round's screen, the device running iOS or Orchard
    /// Linux: Enter at a terminal; --yes once per round where `auto`;
    /// otherwise nothing is restarted and the steps wait for DFU mode by hand.
    fn offer_start(&mut self, out: &mut Out, device: &orchard_flow::Device, auto: bool) {
        self.start_said = true;
        out.event(json!({"event": "needs", "action": "start", "device": device.name, "restart": "recovery", "yes": self.yes}));
        if self.yes && auto {
            out.term.live(None);
            out.muted("Restarting it into recovery mode (--yes)");
            self.pending.push(Event::Continue);
            return;
        }
        if !out.term.tty {
            return;
        }
        out.term.live(None);
        out.term.line(vec![s("  Press ", MUTED), s("Enter", BLUE), s(" to restart it into recovery mode, or put it in DFU mode with the steps above", MUTED)]);
        self.start_key = true;
        out.term.live_restart(vec![s("Waiting for Enter or a device in DFU mode", SUB)]);
        out.term.keys(true);
    }

    fn see(&mut self, out: &mut Out, flow: &Flow) -> Next {
        if let Some((said, why, exit, code)) = failed_asset(flow) {
            out.term.live(None);
            out.fail(said);
            out.muted(&why);
            return Next::Exit(finish(out, exit, code, &why));
        }
        // Another orchard holds the device this run took up: nothing is done
        // to it, and the run ends with the lock's refusal and its hint.
        if let Some(refusal) = &flow.lock_refused {
            out.term.live(None);
            let (said, hint) = refusal.split_once('\n').map_or((refusal.as_str(), None), |(said, hint)| (said, Some(hint)));
            out.fail(said);
            if let Some(hint) = hint {
                out.sub(hint);
            }
            return Next::Exit(finish(out, Exit::Failed, "device-lock", said));
        }
        // Other Apple devices on USB: nothing goes on until they're gone, then
        // the current step is shown again.
        if flow.refusing() && returning_iphone(&flow.state).is_none() {
            if flow.in_the_way() != self.others_said {
                self.others_said = flow.in_the_way().to_vec();
                out.term.live(None);
                let devices: Vec<_> = flow.in_the_way().iter().map(|o| json!({"name": o.name, "mode": o.mode})).collect();
                // With a device named (--ecid, --location) and not there,
                // what is connected is only not it.
                let absent = self.named.is_some() && flow.state.device().is_none();
                // Nothing but devices that other work holds: this run waits
                // for that to finish.
                let in_use = flow.in_use();
                let action = match (in_use.is_some(), absent) {
                    (true, _) => "wait-for-device",
                    (false, true) => "connect-named",
                    (false, false) => "disconnect-others",
                };
                out.event(json!({"event": "needs", "action": action, "devices": devices}));
                out.warn(match (&in_use, &self.named) {
                    (Some(said), _) => said.title.to_owned(),
                    (None, Some(named)) if absent => format!("The device {named} names is not among these"),
                    _ => orchard_flow::SEVERAL_TITLE.to_owned(),
                });
                for other in flow.in_the_way() {
                    out.sub(format!("{} · {}", other.name, other.mode));
                }
                if let Some(said) = &in_use {
                    out.sub(said.hint.clone());
                    out.term.live_restart(vec![s("Waiting for it to be free", SUB)]);
                } else if absent && self.named.as_deref().is_some_and(|n| n.starts_with("--device")) {
                    out.sub("Connect it, or check the board: orchard devices lists each device's.");
                    out.term.live_restart(vec![s("Waiting for the named device", SUB)]);
                } else if absent {
                    out.sub("Connect it, or check the number: orchard devices lists the ECIDs (hex; ideviceinfo's decimal UniqueChipID works too).");
                    out.term.live_restart(vec![s("Waiting for the named device", SUB)]);
                } else {
                    out.sub(self.unplug_hint());
                    out.term.live_restart(vec![s("Waiting for one device", SUB)]);
                }
            }
            return Next::Skip;
        }
        if !self.others_said.is_empty() {
            self.others_said.clear();
            self.last.clear();
        }
        let name_now = state_name(&flow.state);
        let first = name_now != self.last;
        if first {
            out.event(json!({"event": "state", "state": name_now}));
            if name_now != "dfu-again" {
                out.term.keys(false);
            }
            self.retry_key = false;
            self.last = name_now;
        }
        if flow.boot_stalled && !self.stalled {
            self.stalled = true;
            out.event(json!({"event": "needs", "action": "replug"}));
            out.warn(orchard_flow::for_device("Reconnect the cable at your iPad"));
            out.sub(orchard_flow::for_device("Starting it has stalled. Unplugging the cable at your iPad and plugging it back in usually fixes this. It continues by itself."));
        } else if !flow.boot_stalled {
            self.stalled = false;
        }
        // Another program has the device open: named once, with what to do.
        let used = flow.used_by.as_ref().map(|(_, name)| name.clone());
        // The flow drops it whenever the device is off USB for a moment (it
        // changes mode), and has it again right after: the event says each
        // change, the notice stands on the terminal once (UsedNotice).
        let say = self.used_notice.say(used.as_deref(), flow.at.is_some(), Instant::now());
        if used != self.used {
            if let Some(name) = &used {
                out.event(json!({"event": "needs", "action": "quit-program", "program": name}));
            }
            self.used = used.clone();
        }
        if let Some(name) = used.filter(|_| say) {
            out.warn(orchard_flow::for_device(&format!("{name} is using your iPad")));
            out.sub(orchard_flow::for_device("Quit it if starting your iPad doesn't work: it can keep the installer from starting it."));
        }
        // usbmuxd doesn't answer while the device runs iOS: said once per
        // change, with the command that fixes it here.
        if flow.usbmuxd != self.usbmuxd {
            if let Some(problem) = &flow.usbmuxd {
                let (head, body) = problem.text();
                out.event(json!({"event": "needs", "action": "usbmuxd", "installed": problem.installed, "command": problem.command}));
                out.warn(head);
                out.sub(orchard_flow::for_device(&body));
                if problem.command.is_some() {
                    let what = if problem.installed { "start" } else { "install" };
                    out.term.line(vec![s("  Press ", MUTED), s("u", BLUE), s(format!(" to {what} it now (asks for your password)"), MUTED)]);
                }
            } else if self.usbmuxd.is_some() {
                out.event(json!({"event": "usbmuxd", "answers": true}));
            }
            self.usbmuxd = flow.usbmuxd.clone();
        }
        if flow.usbmuxd_fix != self.usbmuxd_fix {
            match &flow.usbmuxd_fix {
                Some(orchard_flow::UsbmuxdFix::Running) => out.sub("Starting usbmuxd…"),
                Some(orchard_flow::UsbmuxdFix::Failed(why)) => {
                    out.warn(format!("That didn't work: {why}"));
                    out.term.line(vec![s("  Press ", MUTED), s("u", BLUE), s(" to try again", MUTED)]);
                }
                None => {}
            }
            self.usbmuxd_fix = flow.usbmuxd_fix.clone();
        }
        // The guided run's phases, one event per change.
        match flow.state.recovery() {
            Some(run) if self.phase_said.as_ref() != Some(&run.phase) => {
                self.phase_said = Some(run.phase.clone());
                let (again, problem) = match &run.phase {
                    Phase::Ready { again, problem } => (*again, problem.clone()),
                    _ => (false, None),
                };
                out.event(json!({"event": "recovery", "phase": phase_name(&run.phase), "device": run.device.name, "seconds": run.timer().map(|(_, d)| d.as_secs()), "again": again, "problem": problem}));
            }
            Some(_) => {}
            None => self.phase_said = None,
        }
        // Enter and Esc need a terminal: without one the DFU steps stay.
        let run = flow.state.recovery().filter(|_| out.term.tty);
        self.guide_ended = run.is_none() && self.guided.take().is_some();
        match &flow.state {
            State::Connect => {
                self.restarting = flow.restarting.clone();
                if first || self.guide_ended {
                    self.waiting = Waiting::new();
                    self.unresponsive_said = false;
                }
                // The installer's other way in, for a board USB shows only in
                // download mode: asked under "Connect your device" (idle).
                self.download = match self.app {
                    App::Installer => flow.download_boards.first().map(|d| (d.board.clone(), orchard_flow::download_link(d))),
                    App::Launcher => None,
                };
                if flow.unresponsive && flow.usbmuxd.is_none() && !self.unresponsive_said {
                    self.unresponsive_said = true;
                    out.event(json!({"event": "needs", "action": "replug"}));
                    out.warn(orchard_runtime::usbmux::unresponsive_text());
                }
            }
            // A device the flow can't go on with as it is: its own steps
            // into DFU mode, once per device and mode.
            State::Found { device, mode, restart, .. }
                if !orchard_flow::rules::found(self.app, &flow.options, device, *mode, *restart).can_continue =>
            {
                let now = (device.id.0.clone(), *mode, *restart);
                // The options can arrive after the device: show the steps for
                // `orchard dfu enter` then, not only when the mode changes.
                let view = orchard_flow::rules::found(self.app, &flow.options, device, *mode, *restart);
                let steps = view.next == orchard_flow::rules::Next::LinuxSteps;
                // An install system running already: the installer goes on
                // with it (its worker opens it), so there is nothing to do.
                let goes_on = self.app == App::Installer && *mode == UsbMode::Install && view.next == orchard_flow::rules::Next::LinuxRunning;
                if goes_on {
                    self.waiting.seen = Some(now.clone());
                }
                if self.waiting.seen.as_ref() != Some(&now) || (steps && !self.waiting.dfu) {
                    self.waiting.seen = Some(now);
                    self.waiting.shown = true;
                    if let Some((exit, code, why)) = found_stop(out, device, *mode, &view, self.wait) {
                        return Next::Exit(finish(out, exit, code, &why));
                    }
                    // Its steps have no guided restart, so the wait starts now.
                    self.waiting.dfu = steps;
                    if steps {
                        self.waiting.since = Instant::now();
                    }
                }
                if !steps {
                    self.waiting.dfu = false;
                }
            }
            // A Found state the flow can go on with (DFU, recovery, iOS):
            // the Linux wait is over.
            State::Found { .. } => {
                self.waiting.dfu = false;
            }
            State::Unsupported { device, not_for: Some(not_for) } => {
                out.term.live(None);
                out.fail(format!("{} isn't available for this {}", not_for.system, device.name));
                out.muted(&not_for.why);
                return Next::Exit(finish(out, Exit::Unsupported, "unavailable", &not_for.why));
            }
            State::Unsupported { device, .. } => {
                out.term.live(None);
                out.fail(format!("This {} isn't supported yet", device.name));
                out.muted("Supported devices: https://github.com/OrchardLinux/orchard/blob/main/docs/compatibility.md");
                return Next::Exit(finish(out, Exit::Unsupported, "unsupported", &device.name));
            }
            State::Several { .. } if first => {
                out.term.live(None);
                out.warn(orchard_flow::SEVERAL_TITLE);
                out.sub(self.unplug_hint());
                out.term.live_restart(vec![s("Waiting for one device in DFU mode", SUB)]);
            }
            _ => {}
        }
        Next::Go { first }
    }
}

/// A question of the sign-in: asked for this state, and seen busy since.
#[derive(Default, Clone, Copy)]
struct Asked {
    asked: bool,
    busy: bool,
}

/// What the options answer before anything is started: the release index,
/// and the password and PIN where files give them. Otherwise what is wrong
/// with them: the words for the person, and the error's message.
fn answers(args: &InstallArgs) -> Result<(String, Option<String>, Option<String>), (String, String)> {
    let wrong = |said: &str, message: &str| Err((said.to_owned(), message.to_owned()));
    // A system of orchard's list by its name: the driver looks it up (no index here).
    if named_system(args).is_some() {
        return answers_besides_index(args).map(|(password, pin)| (String::new(), password, pin));
    }
    let given = args.index.as_deref().or(args.source.as_deref()).map(index_for);
    let Some(index) = given.or_else(last_build) else {
        return wrong(&no_system_said(None), "no distribution given");
    };
    answers_besides_index(args).map(|(password, pin)| (index, password, pin))
}

/// The answers besides the release index: the password and the PIN.
fn answers_besides_index(args: &InstallArgs) -> Result<(Option<String>, Option<String>), (String, String)> {
    let wrong = |said: &str, message: &str| Err((said.to_owned(), message.to_owned()));
    // --split below the system's minimum is refused once its release says it
    // (the split); nothing is ever installed in none.
    if args.split == Some(Some(0)) {
        return wrong("--split takes the GB to give the system", "split too small");
    }
    let secret = |p: &Option<PathBuf>| p.as_ref().map(read_secret).transpose();
    if args.ios.as_deref().is_some_and(|v| ios_answer(v).is_none()) {
        return wrong("--ios takes a version: 14, 15.8, ...", "ios version not a number");
    }
    let (password, pin) = match (secret(&args.password_file), secret(&args.pin_file)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return wrong(&e, &e),
    };
    if password.as_ref().is_some_and(|p| p.chars().count() < 8) {
        return wrong("The password needs 8 or more characters", "password too short");
    }
    if pin.as_ref().is_some_and(|p| p.len() != 6 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return wrong("The lock screen PIN needs exactly 6 digits", "pin not 6 digits");
    }
    Ok((password, pin))
}

/// A layer built on this computer, as the platform the runtime installs.
fn local_platform(layer: &orchard_build::layer::Layer) -> Platform {
    Platform {
        name: layer.platform.clone(),
        boards: layer.boards.clone(),
        layer: Receipt {
            url: format!("file://{}", layer.file.display()),
            bytes: layer.bytes,
            sha256: layer.sha256.clone(),
            expanded_bytes: Some(layer.expanded_bytes),
        },
    }
}

/// Install tools made on this computer, as the runtime installs them: for
/// the root architecture they were made for.
fn local_install_tools(tools: &orchard_build::install_tools::InstallTools) -> (bool, Receipt) {
    let receipt = Receipt { url: format!("file://{}", tools.file.display()), bytes: tools.bytes, sha256: tools.sha256.clone(), expanded_bytes: None };
    (tools.arm(), receipt)
}

/// Whether a kernel of the person's own or install tools from a checkout
/// are built before the run: never for a demo, which builds, fetches and
/// touches nothing.
fn builds_first(demo: bool, kernel: bool, local_tools: bool) -> bool {
    !demo && (kernel || local_tools)
}

pub fn install(global: &Global, args: &InstallArgs) -> ExitCode {
    // A demo is sealed from its first line: nothing below it reaches USB,
    // usbmuxd or the network, whatever the other options ask for.
    if args.demo.is_some() {
        #[cfg(debug_assertions)]
        orchard_runtime::demo::seal();
    }
    // The ramdisk route's programs from a folder: the run's driver reads
    // it from the environment (driver::Options::new).
    if let Some(files) = &args.ramdisk_files {
        // Before any thread of the run starts.
        unsafe { std::env::set_var("ORCHARD_RAMDISK_FILES", files) };
    }
    if let Some(pongo) = &args.pongo {
        unsafe { std::env::set_var("ORCHARD_PONGO", pongo) };
    }
    // The orchard given, from the start (Options sent later can't change it).
    let given = flow_options(args.access_route(), None, &args.tool, args.orchard.as_ref(), args.busy_cpu, true).ok().flatten().map(|o| o.orchard).filter(|_| args.orchard.is_some() || std::env::var_os("ORCHARD_VERSION").is_some());
    // A device waiting in m1n1's proxy is installed from there.
    let first = orchard_flow::Options { orchard: given.unwrap_or_default(), wait_for_start: true, from_proxy: true, ..Default::default() };
    // No system given: one of orchard's list, chosen once the terminal is
    // ours (below). Where it can't be asked (no terminal, --json, --yes,
    // which never chooses a system, or no list) the run ends at once,
    // saying the names it takes.
    let unnamed = args.source.is_none() && args.index.is_none() && (args.demo.is_some() || last_build().is_none());
    // A person at the terminal goes step by step (install_steps).
    let guided = super::term::interactive() && !global.json;
    let list = if unnamed && !guided { systems(global, &first.orchard, args.demo.is_some()).filter(|l| !l.is_empty()) } else { None };
    let answers = match unnamed {
        false => answers(args),
        true if guided => answers_besides_index(args).map(|(password, pin)| (String::new(), password, pin)),
        true => Err((no_system_said(list.as_deref()), "no distribution given".to_owned())),
    };
    let tools_from = install_tools_from(args.install_tools, args.kernel.is_some(), global.data.as_deref());
    // A kernel of the person's own, and install tools from a checkout, are
    // built before the terminal is taken over: the recipes print to stderr
    // as they do for `build`, and stdout stays the events'.
    let local_tools = tools_from == Ok(ToolsFrom::Checkout);
    let built = match (&answers, &tools_from) {
        (Ok(_), Ok(_)) if builds_first(args.demo.is_some(), args.kernel.is_some(), local_tools) => {
            Some(super::build::local_parts(global, global.device.board.as_deref(), args.kernel.as_deref(), local_tools))
        }
        _ => None,
    };
    if guided {
        use super::flow_loop::refused;
        let usage = |why: &str| refused(args, orchard_cache::Error::new(orchard_cache::Code::InvalidInput, why));
        let (index, password, pin) = match &answers {
            Ok(answers) => answers,
            Err((said, _)) => return usage(said),
        };
        if let Err(why) = &tools_from {
            return usage(why);
        }
        if let Some(Err((step, e))) = &built {
            let what = if *step == "kernel" { "the kernel" } else { "the install tools" };
            let error = orchard_cache::Error::new(e.code, format!("{what} couldn't be built: {}", e.message));
            return refused(args, match &e.hint { Some(hint) => error.hint(hint.clone()), None => error });
        }
        let local = built.as_ref().and_then(|built| built.as_ref().ok()).map(|(local, _)| local);
        let given = super::flow_loop::Given {
            index: index.clone(),
            named: named_system(args),
            asks_system: unnamed,
            password: password.clone(),
            pin: pin.clone(),
            options: first.clone(),
            platform: local.and_then(|local| local.layer.as_ref()).map(local_platform),
            kernel: local.and_then(|local| local.layer.as_ref()).map(|layer| (layer.platform.to_string(), layer.boards.clone())),
            tools: local.and_then(|local| local.install_tools.as_ref()).map(local_install_tools),
        };
        return super::flow_loop::install(global, args, &given);
    }
    let mut out = Out { term: Term::new(args.log.as_deref()), json: global.json };
    let (index, password, pin) = match answers {
        Ok(answers) => answers,
        Err((said, message)) => {
            out.fail(said);
            return finish(&mut out, Exit::Usage, "usage", &message);
        }
    };
    if let Err(e) = &tools_from {
        out.fail(e);
        return finish(&mut out, Exit::Usage, "usage", e);
    }
    // After the account's secrets: with - for both, iOS's password is the
    // next line of stdin.
    if let Err(e) = args.kdfu.apply() {
        out.fail(&e);
        return finish(&mut out, Exit::Usage, "usage", &e);
    }
    // --split is the consent to shrink iOS's storage, on the 32-bit boards too.
    orchard_runtime::kloader::set_shrink_allowed(args.split.is_some());
    // The cache's lock comes with the layer and is held to the end: the
    // layer is read from the cache while the system is installed.
    let (kernel, local_tools, _layer_kept) = match built {
        None => (None, None, None),
        Some(Ok((local, kept))) => (local.layer, local.install_tools, Some(kept)),
        Some(Err((step, e))) => {
            let what = if step == "kernel" { "the kernel" } else { "the install tools" };
            out.fail(format!("Couldn't build {what}: {}", e.message));
            if let Some(hint) = &e.hint {
                out.sub(hint);
            }
            let exit = match e.code {
                _ if orchard_build::was_interrupted() => Exit::Interrupted,
                orchard_cache::Code::InvalidInput => Exit::Usage,
                orchard_cache::Code::Network => Exit::Network,
                _ => Exit::Failed,
            };
            return finish(&mut out, exit, step, &e.to_string());
        }
    };
    // An installed system goes back to iOS before the install starts. A 64-bit
    // device already waiting in m1n1's proxy is installed from there directly
    // (first.from_proxy) unless the caller asked to resize iOS, named a resize
    // access route, or asked for a different local --m1n1 build.
    if args.disk.is_none() && args.demo.is_none() {
        if let Some(usb) = running_ours(global) {
            let arm = (usb.mode == orchard_usb::Mode::M1n1).then(|| device_arm(global, false)).flatten();
            if install_restarts_running(args, usb.mode, arm) {
                if let Some(code) = restart_running(global, &mut out, &usb, "the install") {
                    return code;
                }
            }
        }
    }
    catch_interrupts();
    // A 32-bit device, where known now: a system without a 32-bit version
    // is shown so, and isn't installed on it.
    let arm = if named_system(args).is_some() { device_arm(global, args.demo.is_some()) } else { None };
    let named = named_system(args);
    let list = named.as_ref().and_then(|_| systems(global, &first.orchard, args.demo.is_some()));
    // Not available for this device: said before anything is downloaded.
    let not_for = named.as_deref().and_then(|id| list.as_deref().and_then(|l| orchard_runtime::distributions::find(l, id))).and_then(|d| Some((d.system.name.clone(), unavailable_on(&d.system, arm)?.to_owned())));
    if let Some((name, why)) = not_for {
        out.fail(format!("{name} isn't available for this device"));
        out.muted(&why);
        return finish(&mut out, Exit::Unsupported, "unavailable", &why);
    }
    let system = match named {
        Some(id) => {
            match which_channel(args, &id, list.as_deref()) {
                Ok(channel) => Some((id, channel)),
                Err(e) => {
                    out.fail(e.to_string());
                    let hint = e.hint.unwrap_or_default();
                    out.muted(&hint);
                    return finish(&mut out, Exit::Usage, "no-such-channel", &hint);
                }
            }
        }
        None => None,
    };
    // A Galaxy in Samsung's download mode: lk2nd goes onto it first,
    // approved as erasing is, and the install starts it from lk2nd.
    if args.disk.is_none() && args.demo.is_none() {
        if let Some(code) = galaxy_lk2nd(global, args, &mut out) {
            return code;
        }
    }
    out.term.live_restart(vec![s("Reading the release", SUB)]);
    // --disk: the file, and how a taken name is settled (asked here when neither flag says).
    let (disk_answers, answers) = mpsc::channel();
    let disk = args.disk.as_ref().map(|file| DiskFile {
        file: file.clone(),
        clash: if args.replace { Clash::Replace } else if args.another { Clash::Another } else { Clash::Ask },
        answers: Some(std::sync::Arc::new(std::sync::Mutex::new(answers))),
    });
    let (handle, rx) = match start(App::Installer, global, Some(index), system, args.boot.as_deref().or(args.short.route()), args.busy_cpu, args.m1n1.as_deref(), kernel.as_ref().map(local_platform), local_tools.as_ref().map(local_install_tools), disk, args.demo.is_some(), first) {
        Ok(h) => h,
        Err(e) => {
            out.fail(format!("Couldn't start: {e}"));
            return finish(&mut out, Exit::Failed, "start", &e);
        }
    };
    let release = match handle.executor.release() {
        Ok(r) => r,
        Err(e) => {
            out.fail(format!("Couldn't read the release: {e}"));
            return finish(&mut out, Exit::Network, "release", &e.to_string());
        }
    };
    orchard_flow::set_system_name(&release.name);
    // The space the system needs, for the split (the root's download says it too).
    let _ = handle.events.send(Event::Space(orchard_flow::Space::of(release.minimum_bytes, release.recommended_bytes)));
    let name = release.name.clone();
    let user = release.account_user.clone().unwrap_or_else(|| "user".into());
    let wants_pin = release.account_pin;
    out.term.live(None);
    out.event(json!({"event": "release", "name": name, "version": release.version}));
    out.term.line(vec![s("Orchard Installer", TITLE), s(" · ", MUTED), s(format!("{name} {}", release.version), BLUE)]);
    // A disk file's system is started from the file by the install's own
    // kernel; a system that brings its kernel can't be.
    // --usb-debugging names a way in: a system with another one doesn't take it for its own.
    if args.usb_debugging && release.access != Access::Adb {
        let why = wrong_way(&name);
        out.fail(&why);
        return finish(&mut out, Exit::Failed, "usage", &why);
    }
    if release.finishes_itself() && args.disk.is_some() {
        let why = format!("{name} brings its own kernel, which a disk file on this computer can't start. Install it on the device.");
        out.fail(&why);
        return finish(&mut out, Exit::Failed, "disk-unsupported", &why);
    }
    if let (Some(layer), Some(tree)) = (&kernel, &args.kernel) {
        out.muted(format!("With kernel {} from {}, for {}", layer.kernel_release, tree.display(), layer.platform));
    }
    // Which install tools the install system gets, said either way.
    match &local_tools {
        Some(tools) => {
            out.event(json!({"event": "install_tools", "source": "checkout", "checkout": tools.checkout.display().to_string(),
                "commit": tools.commit, "changed": tools.changed, "architecture": tools.architecture,
                "file": tools.file.display().to_string(), "sha256": tools.sha256}));
            out.muted(format!("Install tools from {} ({}, sha256 {})", tools.origin(), tools.file.display(), &tools.sha256[..12]));
        }
        None => {
            let published = release.install_tools.as_ref().map(|r| r.url.rsplit_once('/').map_or(r.url.as_str(), |(base, _)| base).to_owned());
            out.event(json!({"event": "install_tools", "source": "published", "from": published}));
            // On a terminal the build's name: its URL is longer than a row.
            let said = match (&published, out.term.room()) {
                (Some(from), Some(_)) => published_said(from),
                (Some(from), None) => from.clone(),
                (None, _) => "the chosen Orchard".to_owned(),
            };
            out.muted(format!("Install tools published with {said}"));
        }
    }
    let send = |e: Event| {
        let _ = handle.events.send(e);
    };
    match flow_options(args.access_route(), args.boot.as_deref().or(args.short.route()), &args.tool, args.orchard.as_ref(), args.busy_cpu, !args.kdfu.no_kloader) {
        Ok(Some(options)) => send(Event::SetOptions(options)),
        Ok(None) => {}
        Err(why) => return finish(&mut out, Exit::Unsupported, "access", &why),
    }
    let mut shared = Shared::new(App::Installer, args.wait, global);
    shared.yes = args.yes;
    let mut found: Option<UsbMode> = None;
    let mut resize_chosen: Option<bool> = None;
    let mut sign_in = Asked::default();
    let mut code = Asked::default();
    let mut pwned_failed = 0u32;
    // --apple-password-file, read when the sign-in asks.
    if let Some(apple_id) = &args.apple_id {
        orchard_cache::runlog::secret(apple_id);
    }
    let mut apple_password = args.apple_password_file.as_ref().map(read_secret);
    let mut split_done = false;
    // The reason a split was refused, as last said (it is asked again after it),
    // and whether "unlock your iPad" was said.
    let mut split_problem_said: Option<String> = None;
    let mut locked_said = false;
    // The system snapshot: whether its removal was offered, the one being
    // removed (its name) while the companion works on it, and whether the
    // iPadOS line was said.
    // The system snapshot: whether it was offered, and what the companion is
    // doing with it while the run waits (removing, renaming).
    let mut snapshot_offered = false;
    let mut snapshot_busy: Option<bool> = None;
    let mut renamed_said = false;
    let mut ipados_said = false;
    let mut erase_done = false;
    let mut account_sent = false;
    let mut account_continued = false;
    let mut split_layout: Option<(Layout, u32)> = None;
    let mut installed_at: Option<Instant> = None;
    // Since when the system is written, for its speed, and the download
    // the write waits for, as said last.
    let mut writing_at: Option<Instant> = None;
    let mut download_shown: Option<(String, orchard_flow::assets::Asset)> = None;
    let mut reported = 0u8;
    // The split's percent said last without a terminal (every 10).
    let mut split_reported: Option<u32> = None;
    let mut step_said: Option<String> = None;
    let mut ssh_chosen = false;
    let mut slow_said = false;
    let mut lost_said = false;
    let mut ctrl_c_said = false;
    // The ramdisk route's split: whether the run is on that route, and when
    // its first Ctrl-C was said.
    let mut ramdisk_route = false;
    let mut ramdisk_device: Option<String> = None;
    let mut resize_warned: Option<Instant> = None;
    let mut disk_asked = false;
    let mut disk_said = false;
    // After the end block, while the started system may still say it is ready.
    let mut ready_wait: Option<Instant> = None;
    // The newest flow the account's questions saw, not yet gone through here.
    let mut followed: Option<Flow> = None;
    loop {
        out.term.tick();
        shared.tick(&mut out);
        for event in shared.keys(&mut out) {
            send(event);
        }
        let flow = match followed.take() {
            Some(flow) => Some(flow),
            None => match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(flow) => Some(flow),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return finish(&mut out, Exit::Failed, "driver", "the installer stopped"),
            },
        };
        let interrupts = INTERRUPTS.load(Ordering::SeqCst);
        let busy = shared.last == "splitting" || shared.last == "installing" || snapshot_busy.is_some();
        // The ramdisk route's resize: the first Ctrl-C never quits; a second
        // one within RESIZE_QUIT does, as before.
        let resizing = shared.last == "splitting" && ramdisk_route;
        let pressed = if resizing { resize_interrupt(interrupts, resize_warned, Instant::now()) } else { ResizeInterrupt::Quit };
        if !resizing {
            resize_warned = None;
        }
        if resizing && pressed != ResizeInterrupt::Quit {
            match pressed {
                ResizeInterrupt::Warn => {
                    resize_warned = Some(Instant::now());
                    out.warn(orchard_flow::for_device(&format!("iPadOS is being resized. Press Ctrl-C again within {} seconds to cancel the resize and end the installer: iPadOS is put back as it was, and your iPad restarts.", RESIZE_QUIT.as_secs())));
                }
                // A press that came just now stays: it is the second one.
                ResizeInterrupt::Forget if INTERRUPTS.compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() => resize_warned = None,
                _ => {}
            }
        } else if interrupts > 0 {
            if busy && interrupts == 1 {
                if !ctrl_c_said {
                    ctrl_c_said = true;
                    out.warn(orchard_flow::for_device("Wait until it's done: your iPad is working on it. Ctrl-C again quits anyway."));
                }
            } else {
                // The ramdisk route's resize: the second Ctrl-C cancels it.
                // APFS puts iPadOS back as it was, and the device restarts.
                if resizing {
                    out.term.live(None);
                    out.warn(orchard_flow::for_device("Cancelling the resize"));
                    let cache = orchard_cache::store::Store::open(global.cache.as_deref()).map(|s| s.dir().to_owned());
                    let cancelled = match (&ramdisk_device, cache) {
                        (Some(ecid), Ok(cache)) => orchard_runtime::ramdisk_access::cancel(std::path::Path::new(orchard_runtime::usbmux::SOCKET), &cache, ecid, Duration::from_secs(90)),
                        _ => Ok(false),
                    };
                    match cancelled {
                        Ok(true) => out.muted(orchard_flow::for_device("The resize was cancelled. iPadOS is as it was; your iPad restarts.")),
                        Ok(false) => out.fail(orchard_flow::for_device("Your iPad wasn't found to cancel the resize: it goes on by itself")),
                        Err(e) => out.fail(format!("{}: {e}", orchard_flow::for_device("The resize couldn't be cancelled and goes on on your iPad"))),
                    }
                }
                // Leaves a temporary iPadOS by restarting the iPad, as the window does.
                send(Event::Quit);
                std::thread::sleep(Duration::from_secs(2));
                return finish(&mut out, Exit::Interrupted, "interrupted", "Ctrl-C");
            }
        }
        if let Some(since) = ready_wait {
            if flow.as_ref().is_some_and(|f| f.system_ready) {
                out.term.live(None);
                out.event(json!({"event": "ready"}));
                out.term.line(vec![s("✓ ", GREEN), s(format!("{name} is ready"), TITLE)]);
                return finish(&mut out, Exit::Done, "done", "");
            }
            // It didn't say so in time: the end stays as it is.
            if since.elapsed() >= orchard_runtime::ready::listen() {
                out.term.live(None);
                return finish(&mut out, Exit::Done, "done", "");
            }
            continue;
        }
        let Some(flow) = flow else {
            if let Some(code) = idle(&mut out, &shared.last, &mut shared.waiting, args.wait, shared.download.as_ref().map(|d| d.1.as_str()), shared.restarting.as_ref()) {
                return code;
            }
            // The download the install waits for, as it goes on.
            if let Some((said, asset)) = download_shown.as_ref().filter(|_| out.term.tty) {
                let percent = orchard_runtime::exec::fetch_percent(*asset);
                out.term.live(Some(vec![s(said.clone(), SUB), s(format!("  {percent}%"), MUTED)]));
            }
            continue;
        };
        // --disk: a file of the name is there already. Replacing erases it, so it is never the default.
        if let Some(path) = flow.disk_exists.as_ref().filter(|_| !disk_asked) {
            disk_asked = true;
            out.term.live(None);
            out.term.blank();
            out.heading("A disk file is there already", None);
            out.term.line(vec![s(format!("  {path}"), BLUE)]);
            out.sub("Replacing it erases what is on it. Another one goes beside it.");
            let q = vec![s("  ", FG), s("1", BLUE), s(" another disk  ", MUTED), s("2", BLUE), s(" replace it  ", MUTED), s("[1] ", MUTED)];
            match out.term.ask(q, false) {
                Some(a) if a.trim() == "2" => {
                    let sure = out.term.ask(vec![s("  Erase it? Type ", FG), s("yes", BLUE), s(": ", FG)], false);
                    let _ = disk_answers.send(if sure.as_deref() == Some("yes") { Clash::Replace } else { Clash::Another });
                }
                Some(_) => {
                    let _ = disk_answers.send(Clash::Another);
                }
                None => {
                    out.event(json!({"event": "needs", "action": "input", "flag": "--replace or --another"}));
                    out.fail(format!("{path} is there already: run again with --replace (erases it) or --another"));
                    send(Event::Quit);
                    std::thread::sleep(Duration::from_secs(1));
                    return finish(&mut out, Exit::NeedsInput, "needs-input", "--replace or --another");
                }
            }
        }
        if let Some(path) = flow.disk_file.as_ref().filter(|_| !disk_said) {
            disk_said = true;
            out.term.live(None);
            out.event(json!({"event": "disk-file", "path": path}));
            out.muted(format!("Installing into {path}"));
        }
        let first = match shared.see(&mut out, &flow) {
            Next::Skip => continue,
            Next::Exit(code) => return code,
            Next::Go { first } => first,
        };
        ramdisk_route = flow.helper() == Some(orchard_flow::Helper::Ramdisk);
        ramdisk_device = flow.state.device().map(|d| d.id.0.clone()).or(ramdisk_device);
        // Renamed: the iPad restarts without the snapshot (T.3j); the round
        // into DFU mode and the start follow as usual.
        if snapshot_busy == Some(false) && !matches!(flow.state, State::ChooseSplit { .. }) && !renamed_said {
            renamed_said = true;
            snapshot_busy = None;
            out.term.live(None);
            out.ok_note("Renamed the snapshot", orchard_flow::for_device("your iPad restarts without it"));
            ipados_said = false;
            split_done = false;
        }
        // Locked since it started: the iPad's copy of a split can't be read yet.
        let locked = matches!(flow.split_check, Some(orchard_flow::SplitCheck::Locked)) && matches!(flow.state, State::Found { .. });
        if locked && !locked_said {
            out.term.live(None);
            out.warn(orchard_flow::for_device("Unlock your iPad and tap Trust."));
        }
        locked_said = locked;
        match &flow.state {
            State::Connect | State::Several { .. } | State::Unsupported { .. } | State::ChooseSystem { .. } => {}
            // T.15: the split a restart interrupted, continued once the helper runs again.
            State::SplitInterrupted { device, record } => {
                if first {
                    let app_helper = flow.helper().is_some_and(orchard_flow::Helper::is_app);
                    out.term.live(None);
                    out.term.blank();
                    out.warn(orchard_flow::for_device("Your iPad restarted while the storage was being split"));
                    out.para(orchard_flow::for_device(&orchard_flow::resume::interrupted_terminal_text(record, app_helper, &name)));
                    out.event(json!({"event": "split-interrupted", "omarchy_gb": record.omarchy_gb(), "restarts": record.restarts_now(), "helper_app": app_helper}));
                    if app_helper {
                        out.term.live_restart(vec![s(orchard_flow::for_device("Waiting for Orchard Installer on your iPad…"), SUB)]);
                    } else {
                        let _ = device;
                        send(Event::Continue);
                    }
                }
            }
            // T.15b: stopped after restarts at the same step.
            State::SplitStopped { record, .. } => {
                if first {
                    out.term.live(None);
                    out.term.blank();
                    out.fail("The storage couldn't be split");
                    let text = orchard_flow::resume::stopped_text(record, false, orchard_flow::resume::LogWord::Send, &name);
                    out.para(orchard_flow::for_device(&text));
                    if let Some(step) = record.step_text() {
                        out.muted(step);
                    }
                    out.term.blank();
                    send(Event::Quit);
                    std::thread::sleep(Duration::from_secs(1));
                    return finish(&mut out, Exit::Failed, "split-restarts", "the iPad restarted twice at the same point while iPadOS was shrinking");
                }
            }
            State::Restarting { slow, .. } => shared.restarting(&mut out, *slow, first),
            State::EnteringKdfu { .. } | State::KdfuPassword { .. } => {
                if let Some(code) = shared.kdfu(&mut out, &flow.state, &flow.start_log, first, &send) {
                    return code;
                }
            }
            State::HelperInstalling { .. } => {
                if first {
                    sign_in = Asked::default();
                    code = Asked::default();
                    out.term.live(None);
                    out.sub(orchard_flow::for_device("Leave it connected and keep your iPad unlocked."));
                    out.term.live_restart(vec![s("Installing the helper app", FG), s("  about a minute", MUTED)]);
                }
            }
            State::HelperSignIn { problem, busy, .. } => {
                if *busy {
                    if !sign_in.busy {
                        sign_in.busy = true;
                        out.term.live_restart(vec![s("Signing in", SUB)]);
                    }
                } else if !sign_in.asked || sign_in.busy {
                    out.term.live(None);
                    if !sign_in.asked {
                        out.term.blank();
                        out.heading("Sign in with your Apple ID", None);
                        out.sub(orchard_flow::for_device("Your iPad only accepts the helper app when it's signed with an Apple ID. Your sign-in goes only to Apple."));
                        out.muted("With a free Apple ID the signature lasts 7 days.");
                    }
                    if let Some(problem) = problem {
                        out.warn(problem);
                    }
                    // The flags answer once; after a refusal it is asked.
                    let given = !sign_in.asked;
                    sign_in = Asked { asked: true, busy: false };
                    let apple_id = args.apple_id.clone().filter(|_| given).or_else(|| out.term.ask_private(vec![s(format!("  {:<19}", "Apple ID"), SUB)])).filter(|v| !v.trim().is_empty());
                    let password = match (&apple_id, apple_password.take().filter(|_| given)) {
                        (None, _) => None,
                        (Some(_), Some(Ok(password))) => Some(password),
                        (Some(_), Some(Err(e))) => {
                            out.fail(&e);
                            return finish(&mut out, Exit::Usage, "usage", &e);
                        }
                        (Some(_), None) => out.term.ask(vec![s(format!("  {:<19}", "Password"), SUB)], true).filter(|v| !v.is_empty()),
                    };
                    let (Some(apple_id), Some(password)) = (apple_id, password) else {
                        out.event(json!({"event": "needs", "action": "input", "flag": "--apple-id"}));
                        out.fail("Run again with --apple-id ID and --apple-password-file FILE (or - for stdin)");
                        return finish(&mut out, Exit::Usage, "input", "no Apple ID");
                    };
                    send(Event::EditSignIn { apple_id: apple_id.trim().into(), password: password.into() });
                    send(Event::Continue);
                }
            }
            State::HelperCode { problem, busy, .. } => {
                if *busy {
                    if !code.busy {
                        code.busy = true;
                        out.term.live_restart(vec![s("Checking the code", SUB)]);
                    }
                } else if !code.asked || code.busy {
                    out.term.live(None);
                    if !code.asked {
                        out.sub("Enter the code Apple sent to your devices.");
                    }
                    if let Some(problem) = problem {
                        out.warn(problem);
                    }
                    code = Asked { asked: true, busy: false };
                    let Some(typed) = out.term.ask_private(vec![s(format!("  {:<19}", "Code"), SUB)]).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) else {
                        out.event(json!({"event": "needs", "action": "input", "what": "apple-code"}));
                        out.fail("Apple asks for a code it sent to your devices: run this in a terminal to type it");
                        return finish(&mut out, Exit::Usage, "input", "no code");
                    };
                    send(Event::EditCode(typed.into()));
                    send(Event::Continue);
                }
            }
            State::HelperSteps { .. } => {
                if first {
                    let (steps, note) = helper_steps(flow.helper());
                    out.term.live(None);
                    out.event(json!({"event": "needs", "action": "helper-steps", "steps": steps.iter().map(|t| orchard_flow::for_device(t)).collect::<Vec<_>>()}));
                    out.term.blank();
                    out.heading("Set up the helper app", None);
                    out.sub(orchard_flow::for_device("Orchard Installer is now on your iPad. Do these steps there."));
                    for (i, step) in steps.iter().enumerate() {
                        out.term.line(vec![s(format!("  {}  ", i + 1), MUTED), s(orchard_flow::for_device(step), FG)]);
                    }
                    out.term.line(vec![s(format!("  {}", orchard_flow::for_device(note)), YELLOW)]);
                    shared.offer_retry(&mut out, "install the app again");
                    out.term.live_restart(vec![s("Waiting for the helper app", SUB)]);
                }
            }
            State::HelperInstallFailed { reason, .. } => {
                if first {
                    out.term.live(None);
                    out.fail("The helper app couldn't be installed");
                    out.sub(reason);
                    out.sub(orchard_flow::for_device("Your iPad and its data weren't touched."));
                    if !out.term.tty {
                        return finish(&mut out, Exit::Failed, "helper", reason);
                    }
                    shared.offer_retry(&mut out, "try again");
                }
            }
            State::WaitPwned { failed, restarting, .. } => {
                if first {
                    pwned_failed = 0;
                    out.term.live(None);
                    if *restarting {
                        out.sub(orchard_flow::for_device("Your iPad restarts normally first. Wait for it, then use your board."));
                    }
                    out.event(json!({"event": "needs", "action": "pwned-dfu"}));
                    out.sub(orchard_flow::for_device("Put your iPad in pwned DFU mode with your board."));
                    out.term.live_restart(vec![s("Waiting for it in pwned DFU mode", SUB)]);
                }
                if *failed > pwned_failed {
                    pwned_failed = *failed;
                    out.warn(orchard_flow::for_device("That didn't work. Your iPad started iPadOS again. Try again with your board."));
                }
            }
            // 5.23: the steps into download mode; nothing is pressed, the
            // install system starts once the device is there.
            State::DownloadSteps { device } => {
                if first {
                    download_steps(&mut out, device);
                }
            }
            State::UsbAccessNeeded => {
                if first {
                    out.warn("This computer needs to allow USB access for the device. Approving it asks for your password.");
                    send(Event::Continue);
                }
            }
            // One the flow can't go on with shows its steps (Shared::see).
            State::Found { device, mode, restart, .. } if orchard_flow::rules::found(App::Installer, &flow.options, device, *mode, *restart).can_continue => {
                // The kernel built here is one platform's: on a board of
                // another the release's own would go in without a word.
                if let Some(layer) = kernel.as_ref().filter(|layer| !layer.boards.contains(&device.board)) {
                    out.term.live(None);
                    let said = format!("The kernel was built for {} ({}), and this {} is {}", layer.platform, layer.boards.join(", "), device.name, device.board);
                    out.fail(&said);
                    out.sub(format!("Leave --device out with the device in DFU mode, or name it: --device {}", device.board));
                    return finish(&mut out, Exit::Usage, "kernel", &said);
                }
                // Once per mode it is found in: on the way to the split it
                // comes by again (pwned DFU mode, then iPadOS).
                if found != Some(*mode) {
                    found = Some(*mode);
                    shared.waiting.shown = false;
                    shared.waiting.seen = None;
                    out.term.live(None);
                    out.ok(format!("{} {}", device.name, found_in(*mode)));
                    let view = orchard_flow::rules::found(App::Installer, &flow.options, device, *mode, *restart);
                    if view.board_notice {
                        board_notice(&mut out, device);
                    }
                    // --split or --no-split, else chosen here; without a
                    // terminal nothing is resized.
                    // Into kDFU from its own iOS: no helper makes room there.
                    let kdfu = orchard_flow::rules::kdfu_from_ios(&flow.options, device, *mode);
                    let resize = match resize_chosen {
                        Some(resize) => resize,
                        // A disk file: the device's storage isn't touched.
                        None if args.disk.is_some() => false,
                        None if kdfu => false,
                        None if args.split.is_some() => true,
                        None if args.no_split || !out.term.tty => false,
                        // A route named for the resize answers the question:
                        // it is only there to split. The split screen still
                        // asks for the size and what it erases; a run without
                        // a terminal takes --split as its consent, as before.
                        None if args.access_route().is_some() => true,
                        None => {
                            out.term.blank();
                            out.heading("Next, make room", None);
                            let rows = vec![
                                vec![s(format!("{:<24}", "Split the storage"), FG), s(orchard_flow::for_device(&format!("iPadOS gives up space for {name}")), MUTED)],
                                vec![s(format!("{:<24}", "Skip this step"), FG), s(orchard_flow::for_device("only if this iPad has been set up before"), MUTED)],
                            ];
                            match out.term.pick(&rows, 0, "↑ ↓ choose · Enter go on · Esc leave") {
                                Some(index) => index == 0,
                                None => {
                                    send(Event::Quit);
                                    return finish(&mut out, Exit::Interrupted, "interrupted", "left the choice");
                                }
                            }
                        }
                    };
                    resize_chosen = Some(resize);
                    if resize {
                        // "Which iPadOS is on it?", where the device can't say.
                        if view.version_question {
                            let os = args.ios.as_deref().and_then(ios_answer).or_else(|| {
                                let q = vec![s(orchard_flow::for_device("  Which iPadOS is on it? "), FG), s("1", BLUE), s(" 15 or later  ", MUTED), s("2", BLUE), s(" 12 to 14  ", MUTED), s("[1] ", MUTED)];
                                out.term.ask(q, false).map(|a| if a.trim() == "2" { orchard_flow::OsVersion::Below15 } else { orchard_flow::OsVersion::AtLeast15 })
                            });
                            if let Some(os) = os {
                                send(Event::SelectVersion(os));
                            }
                        }
                        // --access names a helper this device doesn't take.
                        if let Some(wanted) = flow.options.helper.filter(|h| orchard_flow::rules::helper_fit(device, *h) == orchard_flow::rules::Fit::No) {
                            // Named, the ramdisk route is never replaced by another.
                            if wanted == orchard_flow::Helper::Ramdisk {
                                out.fail(format!("The ramdisk route isn't available for this {}.", kind_of(device)));
                                return ExitCode::FAILURE;
                            }
                            out.warn(format!("{wanted:?} isn't available for this {}. The installer takes one that is.", kind_of(device)));
                        }
                    }
                    match (*mode, resize) {
                        _ if kdfu => send(Event::Continue),
                        // In pwned DFU mode or m1n1's proxy the install
                        // comes next; making room needs iPadOS first.
                        (UsbMode::PwnedDfu | UsbMode::M1n1, true) => send(Event::MakeRoom),
                        (UsbMode::PwnedDfu | UsbMode::M1n1, false) | (_, true) => send(Event::Continue),
                        // Into the existing split (the window's Skip).
                        (_, false) => {
                            send(Event::Skip);
                            send(Event::ConfirmSkip);
                        }
                    }
                }
            }
            State::Found { .. } => {}
            State::WaitingForIpados { slow, .. } => {
                shared.starting(&mut out, &flow, first);
                if *slow && !slow_said {
                    slow_said = true;
                    // Apple's restore system has no Lock Screen.
                    if flow.helper() == Some(orchard_flow::Helper::Ramdisk) {
                        out.warn(orchard_flow::for_device("Your iPad hasn't answered yet. Apple's restore system can take a few minutes to start."));
                    } else {
                        out.warn(orchard_flow::for_device("Your iPad hasn't answered yet. If it shows the Lock Screen, unlock it."));
                    }
                }
            }
            State::ChooseSplit { layout, omarchy_gb, .. } => {
                // The companion removes or renames the snapshot: wait for its
                // answer (after the restart it removes it by itself, T.3j).
                if flow.snapshot_busy() {
                    if snapshot_busy.is_none() {
                        let removing = flow.removing_snapshot;
                        snapshot_busy = Some(removing);
                        let text = if removing { "Removing the snapshot" } else { orchard_flow::for_device("Renaming the snapshot and restarting your iPad") };
                        out.term.live_restart(vec![s(text, SUB), s("  up to a few minutes", MUTED)]);
                    }
                    continue;
                }
                if let Some(removing) = snapshot_busy.take() {
                    out.term.live(None);
                    match (&flow.snapshot_problem, layout.snapshot_offer()) {
                        (Some(why), Some((_, offer))) => {
                            let (title, body) = orchard_flow::snapshot_failure(layout, offer, why);
                            out.fail(title);
                            out.para(&body);
                        }
                        (Some(why), None) => {
                            out.fail(orchard_flow::for_device("Your iPad didn't remove the snapshot"));
                            out.para(why);
                        }
                        _ if removing => out.ok("Removed the system snapshot"),
                        _ => {}
                    }
                    split_done = false;
                }
                // The split was refused or stopped (no restart): say why, then
                // ask again; with the size given on the command line, stop.
                if flow.split_problem.is_some() && flow.split_problem != split_problem_said {
                    split_problem_said = flow.split_problem.clone();
                    let why = flow.split_problem.clone().unwrap_or_default();
                    out.term.live(None);
                    out.fail(orchard_flow::for_device("Your iPad didn't split the storage"));
                    out.para(&why);
                    out.event(json!({"event": "split-refused", "message": why}));
                    if args.split.is_some() || !out.term.tty {
                        send(Event::Quit);
                        std::thread::sleep(Duration::from_secs(1));
                        return finish(&mut out, Exit::Failed, "split-refused", &why);
                    }
                    split_done = false;
                }
                if !split_done {
                    split_done = true;
                    out.term.live(None);
                    if !ipados_said {
                        ipados_said = true;
                        out.ok(running_said(flow.helper()));
                    }
                    let max = layout.max_omarchy_gb();
                    // The space the system needs, as its release states it.
                    let space = flow.space;
                    let (min, recommended) = (space.minimum_gb(), space.recommended_gb());
                    let snapshot = layout.snapshot.as_ref().map(|s| json!({"name": s.name, "frees_gb": s.frees_gb, "removable": s.removable, "runs_from": s.runs_from, "reason": s.reason}));
                    out.event(json!({"event": "split", "total_gb": layout.total_gb, "ipados_gb": layout.ipados_gb, "ipados_used_gb": layout.ipados_used_gb, "ipados_floor_gb": layout.ipados_kept_gb(), "snapshot": snapshot, "suggested_gb": omarchy_gb, "min_gb": min, "recommended_gb": recommended, "below_recommended": space.below_recommended(*omarchy_gb), "max_gb": max, "after_ipados": layout.outside.iter().map(|p| json!({"name": p.name, "filesystem": p.filesystem, "gb": p.gb})).collect::<Vec<_>>()}));
                    let shown = args.split.flatten().map(|g| g.min(max)).unwrap_or(*omarchy_gb);
                    // On a terminal with colours, and no size given: on the bar.
                    let bar = (out.term.can_choose() && args.split.flatten().is_none() && max >= min).then(|| split_view(layout, &name, min, max));
                    split_overview(&mut out, layout, shown, &name, bar.as_ref());
                    // The system snapshot, whatever the room (T.3c, T.3g, T.3i):
                    // asked once; --remove-snapshot or --yes answer it for
                    // scripts; without a terminal and either, it stays.
                    if let Some((_, offer)) = layout.snapshot_offer().filter(|_| !snapshot_offered) {
                        snapshot_offered = true;
                        snapshot_note(&mut out, layout, offer);
                        let (question, act) = match offer {
                            orchard_flow::SnapshotOffer::Remove => ("  Remove the snapshot? Type ", " to remove it, or press Enter to keep it: "),
                            orchard_flow::SnapshotOffer::RestartAndRemove => ("  Restart and remove it? Type ", " to restart, or press Enter to keep it: "),
                            // Nothing to ask: the note said why it stays.
                            orchard_flow::SnapshotOffer::Kept => ("", ""),
                        };
                        let approved = offer != orchard_flow::SnapshotOffer::Kept
                            && (args.remove_snapshot
                            || args.yes
                            || out.term.ask(vec![s(question, FG), s("yes", BLUE), s(act, FG)], false).is_some_and(|a| matches!(a.trim(), "yes" | "y" | "Y" | "YES" | "Yes")));
                        if approved {
                            let restart = offer == orchard_flow::SnapshotOffer::RestartAndRemove;
                            out.event(json!({"event": if restart { "restart-remove-snapshot" } else { "remove-snapshot" }}));
                            send(if restart { Event::RestartSnapshot } else { Event::RemoveSnapshot });
                            continue;
                        }
                    }
                    // Where iBSS starts it, the whole iPad is offered on every
                    // split (T.16): asked in the run, never by a flag.
                    let whole = flow.whole_ipad_offered() && out.term.tty;
                    if max < min {
                        out.fail(orchard_flow::for_device(&format!("{name} needs at least {min} GB, and iPadOS can spare {max} GB right now")).to_owned());
                        match orchard_flow::no_room_hint(layout) {
                            Some(hint) => out.para(&hint),
                            // A kept snapshot: its title (the note above said
                            // the rest; the question was the offer).
                            None => out.para(&(orchard_flow::snapshot_title(layout) + ".")),
                        }
                        if whole && whole_ipad_consent(&mut out, layout) {
                            use_whole_ipad(&send);
                            continue;
                        }
                        send(Event::Quit);
                        std::thread::sleep(Duration::from_secs(1));
                        return finish(&mut out, Exit::Failed, "no-room", "not enough free space");
                    }
                    if args.split.flatten().is_some_and(|gb| gb < min) {
                        out.fail(format!("--split needs at least {min} GB for {name}"));
                        send(Event::Quit);
                        std::thread::sleep(Duration::from_secs(1));
                        return finish(&mut out, Exit::Usage, "usage", "split too small");
                    }
                    if whole && args.split.is_none() && !args.yes && whole_ipad_asked(&mut out) {
                        if whole_ipad_consent(&mut out, layout) {
                            use_whole_ipad(&send);
                            continue;
                        }
                        // Not approved: the split, as if never asked.
                        out.term.blank();
                    }
                    let gb = loop {
                        let gb = match args.split.flatten() {
                            Some(_) => shown,
                            None if bar.is_some() => match out.term.choose_split(bar.as_ref().expect("checked"), *omarchy_gb) {
                                Some(gb) => {
                                    out.term.blank();
                                    gb
                                }
                                // Left with Esc: nothing was asked of the device.
                                None => {
                                    out.term.blank();
                                    out.muted("Nothing was changed.");
                                    send(Event::Quit);
                                    std::thread::sleep(Duration::from_secs(1));
                                    return finish(&mut out, Exit::Interrupted, "left", "left at the split");
                                }
                            },
                            None => match out.term.ask(vec![s(format!("  Space for {name} in GB "), FG), s(format!("[{omarchy_gb}]"), BLUE), s(format!(" {min}–{max}: "), MUTED)], false) {
                                Some(t) if t.trim().is_empty() => *omarchy_gb,
                                Some(t) => match t.trim().parse::<u32>() {
                                    Ok(gb) if (min..=max).contains(&gb) => {
                                        after_row(&mut out, layout, gb, &name);
                                        gb
                                    }
                                    _ => {
                                        out.fail(format!("Give a size from {min} to {max} GB"));
                                        send(Event::Quit);
                                        std::thread::sleep(Duration::from_secs(1));
                                        return finish(&mut out, Exit::Usage, "usage", "split out of range");
                                    }
                                },
                                None => {
                                    out.event(json!({"event": "needs", "action": "input", "flag": "--split GB", "suggested_gb": omarchy_gb}));
                                    out.fail(format!("How much space for {name}? Run again with --split GB (suggested: {omarchy_gb})"));
                                    send(Event::Quit);
                                    std::thread::sleep(Duration::from_secs(1));
                                    return finish(&mut out, Exit::NeedsInput, "needs-input", "--split GB");
                                }
                            },
                        };
                        // Below the release's recommendation: allowed, after asking
                        // (--yes answers it; without a terminal it goes on).
                        if !space.below_recommended(gb) || args.yes || !out.term.tty {
                            break gb;
                        }
                        out.event(json!({"event": "below-recommended", "gb": gb, "recommended_gb": recommended, "min_gb": min}));
                        let answer = out.term.ask(vec![s(format!("  This is less than the recommended {recommended} GB for {name}. Install anyway? "), FG), s("(y/N)", BLUE), s(": ", FG)], false);
                        if answer.is_some_and(|a| matches!(a.trim(), "y" | "Y" | "yes" | "Yes" | "YES")) {
                            break gb;
                        }
                        // No: the size again, or with --split nothing to ask again.
                        if args.split.flatten().is_some() {
                            out.fail(format!("Nothing was changed. {name} recommends {recommended} GB; iPadOS can spare {max} GB right now."));
                            send(Event::Quit);
                            std::thread::sleep(Duration::from_secs(1));
                            return finish(&mut out, Exit::NeedsInput, "needs-input", "below recommended");
                        }
                    };
                    if !layout.outside.is_empty() && !erase_consent(&mut out, &layout.outside.iter().collect::<Vec<_>>(), args.yes, "Before splitting", &orchard_flow::for_device(&format!("The partitions after iPadOS are erased, and {name} gets their space.")).to_owned()) {
                        send(Event::Quit);
                        std::thread::sleep(Duration::from_secs(1));
                        return finish(&mut out, Exit::NeedsInput, "needs-input", "--yes");
                    }
                    split_layout = Some((layout.clone(), gb));
                    send(Event::SetOmarchySize(gb));
                    send(Event::Approve(true));
                    send(Event::Continue);
                    if !layout.outside.is_empty() {
                        send(Event::Continue);
                    }
                }
            }
            State::Splitting { omarchy_gb, link, progress, .. } => {
                if first {
                    let (grow, ipados) = match &split_layout {
                        Some((l, gb)) => (l.total_gb.saturating_sub(*gb) > l.ipados_gb, l.total_gb.saturating_sub(*gb)),
                        None => (false, 0),
                    };
                    out.term.blank();
                    out.heading("Splitting the storage", None);
                    out.sub(match flow.continuing {
                        // A split a restart interrupted, at the approved size.
                        Some(gb) => orchard_flow::for_device(&format!("Continuing after a restart: iPadOS is shrinking to {gb} GB.")).to_owned(),
                        None if grow => orchard_flow::for_device(&format!("iPadOS is growing to {ipados} GB. This takes a moment.")).to_owned(),
                        None => orchard_flow::for_device(&format!("iPadOS is shrinking to {ipados} GB.")).to_owned(),
                    });
                    out.term.blank();
                    out.warn(orchard_flow::for_device("Keep your iPad connected and leave it alone."));
                    out.sub("It may freeze or look idle for a long time. That doesn't mean it's finished or failed.");
                    out.term.blank();
                    out.term.line(vec![s("  ✓ ", GREEN), s("Check storage", MUTED)]);
                    out.term.live_restart(vec![s(if grow { orchard_flow::for_device("Grow iPadOS") } else { orchard_flow::for_device("Shrink iPadOS") }, FG), s(format!("  {name} gets {omarchy_gb} GB"), MUTED)]);
                }
                // How far the shrink has got, once the companion said (T.4b).
                if let Some(p) = progress {
                    let room = out.term.live_room();
                    out.term.live(Some(shrink_line(orchard_flow::for_device("Shrink iPadOS"), p, room)));
                    let percent = p.percent();
                    if split_reported.is_none_or(|r| percent >= r + 10) {
                        split_reported = Some(percent / 10 * 10);
                        out.event(json!({"event": "progress", "split_percent": percent, "released_bytes": p.released_bytes(), "total_bytes": p.total_bytes()}));
                        if !out.term.tty {
                            out.sub(format!("{} {percent}% · {}", orchard_flow::for_device("Shrink iPadOS"), p.released_text()));
                        }
                    }
                }
                if matches!(link, Link::Lost) && !lost_said {
                    lost_said = true;
                    out.warn(orchard_flow::for_device("The connection to your iPad dropped. It keeps splitting; reconnecting…"));
                } else if matches!(link, Link::Up) {
                    lost_said = false;
                }
            }
            State::SplitDone { omarchy_gb, .. } => {
                if first {
                    let took = out.term.live_secs();
                    out.term.live(None);
                    out.term.line(vec![s("  ✓ ", GREEN), s(orchard_flow::for_device("Resize iPadOS"), MUTED), s(format!("  {}:{:02}", took / 60, took % 60), MUTED)]);
                    out.term.line(vec![s("  ✓ ", GREEN), s("Check the result", MUTED)]);
                    let ipados = split_layout.as_ref().map(|(l, _)| l.total_gb.saturating_sub(*omarchy_gb)).unwrap_or(0);
                    out.term.blank();
                    out.ok_note("The storage is split", orchard_flow::for_device(&format!("iPadOS {ipados} GB · {name} {omarchy_gb} GB")).to_owned());
                    send(Event::Continue);
                }
            }
            State::DfuAgain { device, why, .. } => {
                shared.dfu_again(&mut out, &flow, device, *why, &name, args.wait, first);
            }
            State::NotPrepared { device, env } => {
                out.term.live(None);
                // 32-bit boards are the LwVM ones.
                let (title, what) = orchard_flow::no_room_text(env.as_ref(), &flow.space, &name, device.arm);
                out.fail(orchard_flow::for_device(&title));
                out.sub(orchard_flow::for_device(&what).to_owned());
                out.event(json!({"event": "needs", "action": "input", "flag": "--split"}));
                send(Event::Quit);
                std::thread::sleep(Duration::from_secs(1));
                return finish(&mut out, Exit::NeedsInput, "not-split", "--split");
            }
            State::CreateAccount { account, env, .. } => {
                if !slow_said && flow.start_lost(false) && !orchard_usb::holds_back() {
                    slow_said = true;
                    out.warn(orchard_flow::for_device(orchard_flow::START_LOST));
                }
                if !account_sent {
                    account_sent = true;
                    out.term.live(None);
                    // In DFU mode again (or the first time, into the existing split).
                    if shared.waiting.shown || found.is_none() {
                        found = Some(UsbMode::Dfu);
                        // A Fire TV Stick's is its boot ROM's download mode.
                        out.ok(format!("{} {}", flow.state.device().map(|d| d.name.as_str()).unwrap_or("Your device"), orchard_flow::for_device("in DFU mode")));
                        shared.waiting.shown = false;
                    }
                    // The name this device gets for plain ssh, where it is certain already.
                    let ssh_name = flow.state.device().and_then(|d| orchard_runtime::ssh_config::coming_for(&handle.executor, d));
                    // The device starts meanwhile: in a terminal, what it says
                    // shows above every question still asked (one a file
                    // answered isn't asked).
                    let mut follow = |out: &mut Out| loop {
                        match rx.try_recv() {
                            Ok(next) => {
                                let said = follow_flow(out, &mut shared, &next);
                                followed = Some(next);
                                if !matches!(said, Follow::Go) {
                                    return said;
                                }
                            }
                            Err(TryRecvError::Empty) => return Follow::Go,
                            Err(TryRecvError::Disconnected) => return Follow::Exit(finish(out, Exit::Failed, "driver", "the installer stopped")),
                        }
                    };
                    let following = out.term.tty;
                    let asked = make_account(&mut out, &user, password.clone(), pin.clone().filter(|_| wants_pin), wants_pin, ssh_name.as_deref(), args, (release.no_account, release.access), following.then_some(&mut follow as &mut dyn FnMut(&mut Out) -> Follow));
                    let account = match asked {
                        Ok(account) => account,
                        Err(Stop::NeedsInput) => {
                            send(Event::Quit);
                            std::thread::sleep(Duration::from_secs(1));
                            return finish(&mut out, Exit::NeedsInput, "needs-input", if wants_pin { "--password-file/--pin-file" } else { "--password-file" });
                        }
                        // Starting it didn't work: DFU mode again, and the
                        // questions again when the flow is back here.
                        Err(Stop::Left) => {
                            account_sent = false;
                            continue;
                        }
                        Err(Stop::Exit(code)) => return code,
                    };
                    ssh_chosen = account.ssh;
                    send(Event::EditAccount(account));
                    let booting = match &followed {
                        Some(newer) => matches!(newer.state, State::CreateAccount { env: None, .. }),
                        None => env.is_none(),
                    };
                    if booting {
                        out.term.live_restart(vec![s(orchard_flow::for_device("Your iPad is getting ready"), SUB)]);
                    }
                    // What came meanwhile goes on from the newest flow.
                    if followed.is_some() {
                        continue;
                    }
                }
                // The device is ready; the install goes on once the
                // system's files are there too.
                match download_said(&flow) {
                    Some((said, asset)) => {
                        if download_shown.as_ref().is_none_or(|(_, shown)| *shown != asset) {
                            out.event(json!({"event": "progress", "waiting_for": kebab(&format!("{asset:?}"))}));
                            if !out.term.tty {
                                out.sub(said.clone());
                            }
                            out.term.live_restart(vec![s(said.clone(), SUB)]);
                            download_shown = Some((said.clone(), asset));
                        }
                        if out.term.tty {
                            let percent = orchard_runtime::exec::fetch_percent(asset);
                            out.term.live(Some(vec![s(said, SUB), s(format!("  {percent}%"), MUTED)]));
                        }
                    }
                    None if env.is_some() && account.valid() && !account_continued => {
                        account_continued = true;
                        send(Event::Continue);
                    }
                    None => {}
                }
            }
            // 11.8f: the device's own system goes too, after its backup.
            State::ConfirmErase { device, layout, .. } if device.whole_device => {
                if !erase_done {
                    erase_done = true;
                    out.term.live(None);
                    if !whole_device_consent(&mut out, device, layout, &name, args.yes) {
                        send(Event::Quit);
                        std::thread::sleep(Duration::from_secs(1));
                        return finish(&mut out, Exit::NeedsInput, "needs-input", "--yes");
                    }
                    send(Event::Approve(true));
                    send(Event::Continue);
                }
            }
            State::ConfirmErase { layout, .. } => {
                if !erase_done {
                    erase_done = true;
                    out.term.live(None);
                    if !erase_consent(&mut out, &layout.erased(), args.yes, "Before installing", orchard_flow::erases_text()) {
                        send(Event::Quit);
                        std::thread::sleep(Duration::from_secs(1));
                        return finish(&mut out, Exit::NeedsInput, "needs-input", "--yes");
                    }
                    send(Event::Approve(true));
                    send(Event::Continue);
                }
            }
            State::Installing { percent, streamed, step, link, .. } => {
                if first {
                    installed_at.get_or_insert_with(Instant::now);
                    out.term.live(None);
                    out.term.blank();
                    out.heading(format!("Installing {name}"), Some(orchard_flow::for_device("Keep your iPad connected.").into()));
                    out.term.blank();
                }
                if matches!(link, Link::Lost) && !lost_said {
                    lost_said = true;
                    out.warn(orchard_flow::for_device("The connection to your iPad dropped. Reconnect the cable; it continues where it was."));
                } else if matches!(link, Link::Up) {
                    lost_said = false;
                }
                // A whole device's backup comes first (12.1).
                if let Some(percent) = flow.backup {
                    let what = format!("Backing up the {}", flow.state.device().map(|d| orchard_flow::whole_word(d.model)).unwrap_or("device"));
                    let room = out.term.live_room();
                    out.term.live(Some(write_line(percent as usize, &what, None, false, room)));
                    if !out.term.tty && percent >= reported.saturating_add(10) {
                        reported = percent;
                        out.sub(format!("{what} {percent}%"));
                    }
                } else if let Some((said, asset)) = download_said(&flow) {
                    // Not writing yet (an install that continues comes
                    // here without the account step's wait).
                    if download_shown.as_ref().is_none_or(|(_, shown)| *shown != asset) {
                        out.event(json!({"event": "progress", "waiting_for": kebab(&format!("{asset:?}"))}));
                        if !out.term.tty {
                            out.sub(said.clone());
                        }
                        out.term.live_restart(vec![s(said.clone(), SUB)]);
                        download_shown = Some((said.clone(), asset));
                    }
                    if out.term.tty {
                            let percent = orchard_runtime::exec::fetch_percent(asset);
                        out.term.live(Some(vec![s(said, SUB), s(format!("  {percent}%"), MUTED)]));
                    }
                } else if !*streamed {
                    download_shown = None;
                    let secs = writing_at.get_or_insert_with(Instant::now).elapsed().as_secs_f64().max(0.1);
                    let mb = release.root.bytes as f64 * *percent as f64 / 100.0 / 1e6;
                    let speed = (*percent > 0).then(|| format!("{:.1} MB/s", mb / secs));
                    let room = out.term.live_room();
                    out.term.live(Some(write_line(*percent as usize, "Writing the system", speed.as_deref(), false, room)));
                    if *percent >= reported.saturating_add(10) {
                        reported = *percent;
                        out.event(json!({"event": "progress", "percent": percent}));
                        if !out.term.tty {
                            out.sub(format!("Writing the system {percent}%"));
                        }
                    }
                } else if step != &step_said {
                    step_said = step.clone();
                    if let Some(st) = step {
                        out.event(json!({"event": "progress", "step": st}));
                        let room = out.term.live_room();
                        out.term.live(Some(write_line(100, "Finishing up", Some(st), true, room)));
                    }
                }
            }
            State::InstallFailed { .. } => {
                let why = flow.install_problem.clone().unwrap_or_else(|| "the install system stopped".into());
                out.term.live(None);
                out.term.blank();
                out.fail(format!("{name} couldn't be installed"));
                if let Some(phone) = returning_iphone(&flow.state) {
                    out.sub(PARTLY_WRITTEN);
                    out.muted(&why);
                    IosReturn::Waiting.say(&mut out);
                    let limit = (args.wait != 0).then(|| Duration::from_secs(args.wait));
                    wait_for_ios(&rx, &phone.id, limit).say(&mut out);
                } else {
                    out.sub(flow.install_failed_text());
                    out.muted(&why);
                }
                return finish(&mut out, Exit::Failed, "install-failed", &why);
            }
            State::Starting { device, .. } => {
                let took = installed_at.map(|t| t.elapsed().as_secs_f64());
                out.term.live(None);
                // What the device got: its release and, next to it, the kernel package.
                let installed = handle.executor.release_for(&device.board).unwrap_or_else(|_| release.clone());
                let kernel = handle.executor.resolved_kernel_package(&device.board);
                let mut done = installed_record(&installed.name, &installed.version, kernel.as_ref());
                done["event"] = json!("done");
                done["installed_in"] = json!(took);
                // (USB debugging has no sign-in to name: adb finds the device itself.)
                let by_adb = release.access == Access::Adb;
                let (ssh_chosen, adb_chosen) = (ssh_chosen && !by_adb, ssh_chosen && by_adb);
                if by_adb {
                    done["usb_debugging"] = json!(adb_chosen);
                }
                done["ssh"] = json!(ssh_chosen.then(|| flow.ssh_name.clone().unwrap_or_else(|| format!("{user}@{}", orchard_flow::USB_ADDRESS))));
                out.event(done);
                if installed_at.is_some() {
                    let room = out.term.room();
                    out.term.line(write_line(100, "Written and checked", None, false, room));
                }
                out.term.blank();
                // A system with its own kernel is not started by the install: the device restarts.
                let own_kernel = installed.finishes_itself();
                out.term.line(vec![s("✓ ", GREEN), s(format!("{name} is {}", if own_kernel { "installed" } else { "starting" }), TITLE)]);
                if let Some(t) = took {
                    let mut l = vec![s("  ", FG)];
                    l.extend(gradient(&format!("Installed in {t:.1}s")));
                    out.term.line(l);
                }
                out.term.blank();
                // Its storage is a disk file here: served on, as `launch --disk` serves it.
                if let Some(path) = &flow.disk_file {
                    return serve_started(&mut out, path);
                }
                // 12.3f: a device that starts by itself where it belongs: that
                // is all there is to say.
                if let Some(line) = orchard_flow::after_install(device.model) {
                    out.sub(line);
                    return finish(&mut out, Exit::Done, "done", "");
                }
                out.heading(if own_kernel { "Starting it" } else { "Starting it again later" }, None);
                if let Some(line) = orchard_flow::starts_by_itself(device.model, &name) {
                    out.sub(line);
                } else {
                    starting_again(&mut out, &name, flow.whole_ipad);
                }
                // Nothing of it runs yet: no sign-in to name, no accessory to allow, nothing to wait for.
                if own_kernel {
                    return finish(&mut out, Exit::Done, "done", "");
                }
                if ssh_chosen {
                    out.term.blank();
                    out.heading("Signing in from this computer", None);
                    out.term.line(vec![s(format!("  {}", orchard_flow::ssh_command(&user, flow.ssh_name.as_deref())), BLUE)]);
                }
                // The started system's USB network is a new accessory to
                // macOS: under the sign-in, which needs it.
                if cfg!(target_os = "macos") {
                    if !ssh_chosen {
                        out.term.blank();
                    }
                    out.warn(orchard_flow::ALLOW_ACCESSORY);
                }
                // A release that names a ready file: the system says when it is ready.
                if release.ready.is_some() && !flow.system_ready && !orchard_runtime::ready::listen().is_zero() {
                    out.term.blank();
                    out.term.live_restart(vec![s(format!("Waiting until {name} is ready"), SUB)]);
                    ready_wait = Some(Instant::now());
                    continue;
                }
                return finish(&mut out, Exit::Done, "done", "");
            }
            State::Launching { .. } | State::ChooseEntry { .. } | State::NothingInstalled { .. } => {}
        }
    }
}

/// What --usb-debugging gets from a system whose way in is SSH.
pub fn wrong_way(name: &str) -> String {
    format!("--usb-debugging: {name} lets this computer in by SSH, not by USB debugging. Use --ssh.")
}

/// Under 12.3's "Starting it again later": what a restart does, and the way
/// back, where the device doesn't start the system by itself.
fn starting_again(out: &mut Out, name: &str, whole_ipad: bool) {
    let restart = if whole_ipad { orchard_flow::RESTART_WITHOUT_IPADOS } else { "After a restart your iPad starts iPadOS as usual." };
    out.sub(orchard_flow::for_device(&format!("{restart} To start {name},")).to_owned());
    out.term.line(vec![s("  run ", SUB), s("orchard launch", BLUE), s(orchard_flow::for_device(" and put your iPad in DFU mode."), SUB)]);
}

/// 12.3 for a system installed into a disk file: it started from the file,
/// which this run serves until the system shuts down and lets it go (as
/// `orchard launch --disk` does, in its words).
fn serve_started(out: &mut Out, path: &str) -> ExitCode {
    out.sub("Its disk is this file: keep this running until the system shuts down.");
    out.term.line(vec![s(format!("  {path}"), BLUE)]);
    out.term.blank();
    out.heading("Starting it again later", None);
    out.term.line(vec![s("  run ", SUB), s("orchard launch --disk", BLUE)]);
    let awake = orchard_runtime::disk_file::Awake::hold("Serving a running system's disk (orchard install --disk)");
    out.term.blank();
    out.muted(if awake.held() { "This computer stays awake while it serves the disk" } else { "This computer may still go to sleep, which pauses the system until it wakes" });
    out.event(json!({"event": "disk-served"}));
    out.term.live_restart(vec![s("Serving its disk", SUB)]);
    let mut warned = false;
    while orchard_runtime::disk_file::serving() {
        // The third Ctrl-C ends the run (on_interrupt), like pulling the power.
        if INTERRUPTS.load(Ordering::SeqCst) >= 1 && !warned {
            warned = true;
            out.term.live(None);
            out.warn("The system's disk is served from here: shut the system down first. Ctrl-C twice more stops anyway, like pulling the power.");
            out.term.live_restart(vec![s("Serving its disk", SUB)]);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    drop(awake);
    out.term.live(None);
    out.muted("The system shut down and let its disk go.");
    finish(out, Exit::Done, "done", "")
}

/// Why the account's questions ended without an account.
enum Stop {
    /// Without a terminal, an answer no flag gave.
    NeedsInput,
    /// The flow left the account's step (starting the device didn't work).
    Left,
    /// The run ends (the flow said so meanwhile).
    Exit(ExitCode),
}

/// What following the flow says while a question is open.
enum Follow {
    Go,
    Left,
    Exit(ExitCode),
}

/// A flow that came while the account is typed: what the run says for it
/// goes above the question (a stalled start rings the bell too), and once
/// the flow has left the account's step the question gives way.
fn follow_flow(out: &mut Out, shared: &mut Shared, flow: &Flow) -> Follow {
    if !matches!(flow.state, State::CreateAccount { .. }) {
        return Follow::Left;
    }
    let stalled = shared.stalled;
    if let Next::Exit(code) = shared.see(out, flow) {
        return Follow::Exit(code);
    }
    if shared.stalled && !stalled {
        out.term.bell();
    }
    Follow::Go
}

/// A question's answer, read key by key while FOLLOW keeps up with the
/// flow; as `Term::ask` without FOLLOW. None without a terminal.
fn ask(out: &mut Out, prompt: Vec<Span>, secret: bool, follow: &mut Option<&mut dyn FnMut(&mut Out) -> Follow>) -> Result<Option<String>, Stop> {
    let Some(follow) = follow.as_mut().filter(|_| out.term.tty) else {
        return Ok(out.term.ask(prompt, secret));
    };
    // Key mode off first: the reader puts back the mode it found.
    out.term.keys(false);
    let Some(keys) = KeyReader::start() else {
        return Ok(out.term.ask(prompt, secret));
    };
    out.term.open_prompt(prompt, secret);
    let ended = loop {
        match keys.next(Duration::from_millis(100)) {
            Typed::Byte(byte) if out.term.prompt_key(byte) => break Ok(()),
            // The terminal gone: what was typed, as a line read to its end.
            Typed::Gone => break Ok(()),
            Typed::Nothing => out.term.prompt_pause(),
            Typed::Byte(_) => {}
        }
        match follow(out) {
            Follow::Go => {}
            Follow::Left => break Err(Stop::Left),
            Follow::Exit(code) => break Err(Stop::Exit(code)),
        }
    };
    let typed = out.term.close_prompt(ended.is_ok());
    drop(keys);
    ended.map(|()| Some(typed))
}

/// The account from the flags or the prompts (T.6), checked as the window checks it;
/// the PIN only where the release asks for one (WANTS_PIN). FOLLOW keeps up
/// with the flow while a question is open.
#[allow(clippy::too_many_arguments)]
fn make_account(out: &mut Out, user: &str, password: Option<String>, pin: Option<String>, wants_pin: bool, ssh_name: Option<&str>, args: &InstallArgs, (no_account, access): (bool, Access), mut follow: Option<&mut dyn FnMut(&mut Out) -> Follow>) -> Result<orchard_flow::Account, Stop> {
    // A system without an account here (it asks its owner itself): no
    // questions but the one for this computer's way in, where it has one.
    if no_account {
        if cfg!(target_os = "macos") {
            out.term.blank();
            out.warn(orchard_flow::ALLOW_ACCESSORY);
        }
        let ssh = access == Access::Adb && this_computer_in(out, args, access, user, ssh_name, &mut follow)?;
        return Ok(orchard_flow::Account { ssh, none: true, ..Default::default() });
    }
    out.term.blank();
    out.heading("Create your account", Some(orchard_flow::for_device("Your iPad is getting ready in the meantime.").into()));
    if cfg!(target_os = "macos") {
        out.warn(orchard_flow::ALLOW_ACCESSORY);
    }
    out.term.blank();
    out.term.line(vec![s(format!("  {:<19}", "Username"), SUB), s(user, FG)]);
    let password = secret_pair(out, "Password", "Repeat password", "--password-file", password, "password", |p| (p.chars().count() >= 8).then_some(()).ok_or("The password needs 8 or more characters"), &mut follow)?;
    let pin = if wants_pin {
        secret_pair(out, "Lock screen PIN", "Repeat PIN", "--pin-file", pin, "PIN", |p| (p.len() == 6 && p.bytes().all(|b| b.is_ascii_digit())).then_some(()).ok_or("The PIN needs exactly 6 digits"), &mut follow)?
    } else {
        String::new()
    };
    let ssh = this_computer_in(out, args, access, user, ssh_name, &mut follow)?;
    Ok(orchard_flow::Account { username: user.to_owned(), password: password.clone(), password_again: password, pin: pin.clone(), pin_again: pin, ssh, pin_asked: wants_pin, none: false })
}

/// "Allow this computer in?": SSH with its keys, or for a system whose way
/// in that is (`access = "adb"`), USB debugging with its adb key. From
/// --ssh and --no-ssh, else asked on a terminal.
fn this_computer_in(out: &mut Out, args: &InstallArgs, access: Access, user: &str, ssh_name: Option<&str>, follow: &mut Option<&mut dyn FnMut(&mut Out) -> Follow>) -> Result<bool, Stop> {
    if args.ssh || args.usb_debugging {
        return Ok(true);
    }
    if args.no_ssh || !out.term.tty {
        return Ok(false);
    }
    out.term.blank();
    let what = if access == Access::Adb { "USB debugging" } else { "SSH" };
    let answer = ask(out, vec![s(format!("  Allow {what} from this computer? "), FG), s("[y/N] ", MUTED)], false, follow)?;
    let yes = matches!(answer.as_deref().map(str::trim), Some("y" | "Y" | "yes"));
    if yes {
        out.muted(match access {
            Access::Adb => "Adds this computer's adb key: adb reaches the device over the USB cable, without a question on its screen.".to_owned(),
            Access::Ssh => format!("Adds this computer's keys: {} over the USB cable, no password.", orchard_flow::ssh_command(user, ssh_name)),
        });
    }
    Ok(yes)
}

/// A password or PIN from its flag, or asked twice until both match and CHECK passes.
#[allow(clippy::too_many_arguments)]
fn secret_pair(out: &mut Out, label: &str, again: &str, flag: &str, given: Option<String>, what: &str, check: impl Fn(&str) -> Result<(), &'static str>, follow: &mut Option<&mut dyn FnMut(&mut Out) -> Follow>) -> Result<String, Stop> {
    if let Some(v) = given {
        out.term.line(vec![s(format!("  {label:<19}"), SUB), s(format!("from {flag}"), MUTED)]);
        return Ok(v);
    }
    loop {
        let a = ask(out, vec![s(format!("  {label:<19}"), SUB)], true, follow)?;
        let b = match a {
            Some(_) => ask(out, vec![s(format!("  {again:<19}"), SUB)], true, follow)?,
            None => None,
        };
        match (a, b) {
            (Some(a), Some(b)) if a != b => out.warn(format!("The {what}s don't match. Once more:")),
            (Some(a), Some(_)) => match check(&a) {
                Ok(()) => return Ok(a),
                Err(why) => out.warn(format!("{why}. Once more:")),
            },
            _ => {
                out.event(json!({"event": "needs", "action": "input", "flag": flag}));
                out.fail(format!("Run again with {flag} FILE (or - for stdin)"));
                return Err(Stop::NeedsInput);
            }
        }
    }
}

/// An entry's title as the list shows it: without the kernel release that
/// `orchard kernel add` writes into it ("Omarchy A (7.3.0-…)"), which has
/// its own column.
fn shown_title(e: &orchard_flow::Entry) -> &str {
    let suffix = format!(" ({})", e.kernel);
    match e.title.strip_suffix(suffix.as_str()) {
        Some(title) if !e.kernel.is_empty() && !title.trim().is_empty() => title.trim_end(),
        _ => &e.title,
    }
}

/// The part of `release` the other releases don't share: what is left
/// between the longest start and the longest end (in `-` parts) it has in
/// common with any of them ("dev-flip2" of 7.3.0-rc1-dev-flip2-orchard-apple-16k
/// beside 7.3.0-rc1-orchard-apple-16k; nothing for the latter).
fn distinguishing(release: &str, others: &[&str]) -> String {
    let parts: Vec<&str> = release.split('-').collect();
    let (mut head, mut tail) = (0, 0);
    for other in others {
        let theirs: Vec<&str> = other.split('-').collect();
        head = head.max(parts.iter().zip(&theirs).take_while(|(a, b)| a == b).count());
        tail = tail.max(parts.iter().rev().zip(theirs.iter().rev()).take_while(|(a, b)| a == b).count());
    }
    match head + tail < parts.len() {
        true => parts[head..parts.len() - tail].join("-"),
        false => String::new(),
    }
}

/// Each entry's name, the title once: with the word of its release that
/// tells it apart from entries of the same title ("Omarchy A dev-flip2"),
/// and with its ID where that still leaves two the same.
pub(super) fn entry_labels(entries: &[orchard_flow::Entry]) -> Vec<String> {
    let titles: Vec<&str> = entries.iter().map(shown_title).collect();
    let labels: Vec<String> = entries
        .iter()
        .zip(&titles)
        .map(|(e, &title)| {
            let others: Vec<&str> = entries.iter().zip(&titles).filter(|(o, &t)| t == title && o.id != e.id).map(|(o, _)| o.kernel.as_str()).collect();
            match others.is_empty() {
                true => title.to_owned(),
                false => match distinguishing(&e.kernel, &others) {
                    word if word.is_empty() => title.to_owned(),
                    word => format!("{title} {word}"),
                },
            }
        })
        .collect();
    labels.iter().zip(entries).map(|(l, e)| if labels.iter().filter(|&o| o == l).count() > 1 { format!("{l} ({})", e.id) } else { l.clone() }).collect()
}

/// The list's rows: each entry's name, and its kernel beside it, once.
/// (The label that tells two of a name apart does it by the kernel too:
/// a row shows it only where the kernel doesn't.)
pub(super) fn entry_rows(entries: &[orchard_flow::Entry]) -> Vec<(String, String)> {
    let labels = entry_labels(entries);
    entries
        .iter()
        .zip(labels)
        .map(|(entry, label)| {
            let title = shown_title(entry);
            let twin = entries.iter().any(|other| other.id != entry.id && shown_title(other) == title && other.kernel == entry.kernel);
            (if twin || entry.kernel.is_empty() { label } else { title.to_owned() }, entry.kernel.clone())
        })
        .collect()
}

/// `text` in at most `max` characters, cut at the end with "…".
fn cut_end(text: &str, max: usize) -> String {
    match text.chars().count() > max {
        true => text.chars().take(max.saturating_sub(1)).chain(['…']).collect(),
        false => text.to_owned(),
    }
}

/// `text` in at most `max` characters, cut in the middle with "…": its
/// start and its distinguishing end stay ("7.3.0-rc1-dev-flip2…apple-16k").
fn cut_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max || max < 3 {
        return text.to_owned();
    }
    let tail = (max - 1) / 3;
    let head = max - 1 - tail;
    chars[..head].iter().chain(['…'].iter()).chain(&chars[chars.len() - tail..]).collect()
}

/// The columns what a launch prints may take: the terminal's
/// ([`Term::room`]: COLUMNS or the terminal's own width); no limit off a
/// terminal, with --json, or where neither says.
fn width(out: &Out) -> Option<usize> {
    if out.json {
        return None;
    }
    out.term.room()
}

/// The columns of the entry list, each padded to its longest value with
/// three spaces between them: the ID where `ids` (--list, for --entry ID),
/// the name ([`entry_labels`]), the kernel release (left out of --list
/// where every ID carries its release already), and "(default)" on the
/// entry m1n1 starts by itself. Rows start `indent` characters in and fit
/// `width`: the release is cut in the middle first, then the name, the ID
/// (what --entry takes) last, instead of the line wrapping.
fn entry_cells(entries: &[orchard_flow::Entry], ids: bool, indent: usize, width: Option<usize>) -> Vec<Vec<String>> {
    let labels = entry_labels(entries);
    let releases = !ids || entries.iter().any(|e| e.kernel.is_empty() || !e.id.contains(&e.kernel));
    let mut rows: Vec<Vec<String>> = entries
        .iter()
        .zip(labels)
        .map(|(e, label)| {
            let mut row = if ids { vec![e.id.clone()] } else { Vec::new() };
            row.push(label);
            if releases {
                row.push(e.kernel.clone());
            }
            row.push(if e.default { "(default)".into() } else { String::new() });
            row
        })
        .collect();
    let columns = rows.first().map_or(0, Vec::len);
    let longest = |rows: &[Vec<String>], c: usize| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0);
    if let Some(width) = width {
        let label = usize::from(ids);
        let kernel = releases.then_some(label + 1);
        // Column, smallest it gets, cut in the middle.
        let order = kernel.map(|c| (c, 10, true)).into_iter().chain([(label, 10, false)]).chain(ids.then_some((0, 16, true)));
        for (c, least, middle) in order {
            let marks = longest(&rows, columns - 1);
            let used: usize = indent + (0..columns - 1).map(|c| longest(&rows, c) + 3).sum::<usize>() + marks;
            let used = if marks == 0 { used - 3 } else { used };
            if used <= width {
                break;
            }
            let room = longest(&rows, c).saturating_sub(used - width).max(least);
            for row in &mut rows {
                row[c] = if middle { cut_middle(&row[c], room) } else { cut_end(&row[c], room) };
            }
        }
    }
    let widths: Vec<usize> = (0..columns).map(|c| longest(&rows, c)).collect();
    rows.into_iter()
        .map(|row| {
            let last = row.len() - 1;
            let mut cells: Vec<String> = row.into_iter().enumerate().map(|(c, cell)| if c == last { cell } else { format!("{cell:<w$}   ", w = widths[c]) }).collect();
            // No mark: no spaces at the end of the line.
            if cells[last].is_empty() {
                cells.pop();
                if let Some(cell) = cells.last_mut() {
                    cell.truncate(cell.trim_end().len());
                }
            }
            cells
        })
        .collect()
}

/// One entry's row in colour: the ID blue, the kernel muted, the default green.
fn entry_spans(cells: Vec<String>, ids: bool) -> Vec<Span> {
    let colours: &[_] = if ids { &[BLUE, FG, MUTED, GREEN] } else { &[FG, MUTED, GREEN] };
    cells.into_iter().zip(colours).map(|(cell, &colour)| s(cell, colour)).collect()
}

/// A title without a release in parentheses at its end, as `orchard kernel
/// add` writes one ("Omarchy A (7.3.0-…)"), where the entry isn't known.
fn bare_title(title: &str) -> String {
    match title.strip_suffix(')').and_then(|t| t.rsplit_once(" (")) {
        Some((name, release)) if !name.trim().is_empty() && release.starts_with(|c: char| c.is_ascii_digit()) => name.trim_end().to_owned(),
        _ => title.to_owned(),
    }
}

/// "✓ Starting NAME  it continues on your iPad", in `width`: the name cut
/// at its end where it must, the note on a line of its own where it
/// doesn't fit beside it.
fn say_starting(out: &mut Out, name: &str, width: Option<usize>) {
    let note = orchard_flow::for_device("it continues on your iPad");
    let text = |name: &str| format!("Starting {name}");
    match width {
        Some(w) if 2 + text(name).chars().count() + 2 + note.chars().count() > w => {
            out.ok(cut_end(&text(name), w.saturating_sub(2)));
            out.sub(note);
        }
        _ => out.ok_note(text(name), note),
    }
}

/// Which entry a launch starts: the one --entry names; else the only one,
/// or the default (m1n1's own: the one it starts by itself), without a
/// menu. The menu is for a terminal where none is the default; without a
/// terminal the first starts.
fn choose_entry(out: &mut Out, args: &LaunchArgs, entries: &[orchard_flow::Entry], selected: usize) -> Result<usize, ExitCode> {
    out.term.live(None);
    out.event(json!({"event": "systems", "entries": entries.iter().map(|e| json!({"id": e.id, "title": e.title, "kernel": e.kernel, "default": e.default})).collect::<Vec<_>>()}));
    let count = entries.len();
    if args.list {
        out.term.blank();
        for cells in entry_cells(entries, true, 2, width(out)) {
            let mut row = vec![s("  ", FG)];
            row.extend(entry_spans(cells, true));
            out.term.line(row);
        }
        return Err(finish(out, Exit::Done, "done", ""));
    }
    if entries.is_empty() {
        out.fail("No installed system was found");
        return Err(finish(out, Exit::Failed, "nothing-installed", "no installed system"));
    }
    let default = entries.iter().position(|e| e.default);
    let index = match &args.entry {
        Some(id) => match entries.iter().position(|e| &e.id == id) {
            Some(i) => i,
            None => {
                out.fail(format!("No boot entry {id}; orchard launch --list shows them"));
                return Err(finish(out, Exit::Usage, "usage", "unknown entry"));
            }
        },
        None if count == 1 => 0,
        None if default.is_some() => default.unwrap_or(selected),
        // Without a terminal the first starts.
        None if !out.term.tty => selected,
        None => {
            out.term.blank();
            out.heading("Choose a system", None);
            let rows: Vec<Vec<Span>> = entry_cells(entries, false, 4, width(out)).into_iter().map(|cells| entry_spans(cells, false)).collect();
            match out.term.pick(&rows, selected, "↑ ↓ choose · Enter start · Esc leave") {
                Some(index) => index,
                None => {
                    out.muted(orchard_flow::for_device("Nothing started. To start a system, put your iPad in DFU mode and run this again."));
                    return Err(finish(out, Exit::Interrupted, "interrupted", "left the list"));
                }
            }
        }
    };
    Ok(index)
}

/// `--from-proxy`: the device waits in m1n1's proxy already.
fn launch_connected(global: &Global, args: &LaunchArgs, out: &mut Out) -> Option<ExitCode> {
    let usb = match running_ours(global) {
        Some(usb) if usb.mode == orchard_usb::Mode::M1n1 => usb,
        _ => {
            let e = "no device in m1n1's proxy on USB (orchard devices lists what is there)";
            out.fail(e);
            return Some(finish(out, Exit::NoDevice, "proxy", e));
        }
    };
    parked(args, out, &usb)
}

/// The one device the run means (all of them without --ecid or --location)
/// that runs something of ours already: m1n1's proxy, where an earlier
/// start ended, or the installed system. None when there is not exactly one.
pub(super) fn running_ours(global: &Global) -> Option<orchard_usb::Device> {
    use orchard_usb::{Mode, System};
    let listed = orchard_usb::list().ok()?;
    let selector = global.selector(None);
    let named = selector.named();
    let apple: Vec<&orchard_usb::Device> = listed.iter().filter(|d| orchard_usb::apple_device(d) && selector.matches(d)).collect();
    // Without a device named, only a lone device is the one meant.
    if !named && apple.len() != 1 {
        return None;
    }
    let ours: Vec<&orchard_usb::Device> =
        apple.into_iter().filter(|d| d.mode == Mode::M1n1 || (d.mode == Mode::Linux && d.system == Some(System::Installed))).collect();
    match ours[..] {
        [one] => Some(one.clone()),
        _ => None,
    }
}

/// Waits up to `limit` for the device at `location` to leave USB in `mode`
/// (a restart under way).
pub(super) fn wait_gone(location: &str, mode: orchard_usb::Mode, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        match orchard_usb::list() {
            Ok(listed) if !listed.iter().any(|d| d.location == location && d.mode == mode) => return true,
            _ => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    false
}

/// A device waiting in m1n1's proxy (an earlier start ended there, or
/// `--from-proxy`): the entry starts from it where the m1n1 that runs can
/// start it. Otherwise the device restarts into its own iOS and None lets
/// the launch go on from there, with an m1n1 that can; where there is
/// nothing to start it restarts too and the run ends.
fn parked(args: &LaunchArgs, out: &mut Out, usb: &orchard_usb::Device) -> Option<ExitCode> {
    use orchard_runtime::launcher;
    out.ok("The device waits in m1n1's proxy (where an earlier start ended)");
    let restart_from = |out: &mut Out, why: &str| {
        out.sub(format!("{why}: restarting it into its own system; the launch goes on from there."));
        launcher::restart_at(usb);
        wait_gone(&usb.location, orchard_usb::Mode::M1n1, Duration::from_secs(15));
    };
    if args.m1n1.is_some() || args.index.is_some() {
        restart_from(out, "Another m1n1 was asked for");
        return None;
    }
    let (mut manager, entries) = match launcher::list_connected(usb, Some("the m1n1 already running")) {
        Ok(listed) => listed,
        Err(e) => {
            out.warn(&e);
            restart_from(out, "It can't start the system");
            return None;
        }
    };
    if entries.is_empty() {
        launcher::restart(&mut manager);
        out.fail(orchard_flow::for_device("Nothing to start on this iPad"));
        out.sub("No installed system was found on it. Install one first. It restarts into its own system.");
        return Some(finish(out, Exit::Failed, "nothing-installed", "no installed system"));
    }
    let default = entries.iter().position(|entry| entry.default).unwrap_or(0);
    let index = match choose_entry(out, args, &entries, default) {
        Ok(index) => index,
        Err(status) => {
            // --list leaves it where it is: --from-proxy --entry ID starts one.
            if !args.list {
                launcher::restart(&mut manager);
            }
            return Some(status);
        }
    };
    let entry = &entries[index];
    if let Err(e) = manager.start(&entry.id) {
        launcher::restart(&mut manager);
        out.fail(e.to_string());
        out.sub("It restarts into its own system.");
        return Some(finish(out, Exit::Failed, "boot", &e.to_string()));
    }
    out.event(json!({"event": "done", "started": entry.title}));
    let w = width(out);
    say_starting(out, &entry_labels(&entries)[index], w);
    Some(finish(out, Exit::Done, "done", ""))
}

/// The installed system runs on the device already. A plain launch is done;
/// one that names an entry (or lists them) goes on (None): the flow
/// restarts the system straight into recovery mode, as `orchard dfu enter`
/// does, with the button steps where that can't be done
/// ([`restarts_linux`]).
fn linux_running(args: &LaunchArgs, out: &mut Out) -> Option<ExitCode> {
    if restarts_linux(args) {
        return None;
    }
    out.event(json!({"event": "done", "running": orchard_flow::system_name()}));
    out.ok(format!("{} is running on it already", orchard_flow::system_name()));
    out.sub("To start another entry: orchard launch --entry ID (it restarts the system first).");
    Some(finish(out, Exit::Done, "done", ""))
}

/// A launch that names an entry or lists them restarts a running installed
/// system into recovery mode (the flow's Options::restart_linux).
pub(super) fn restarts_linux(args: &LaunchArgs) -> bool {
    args.entry.is_some() || args.list
}

/// Whether the non-interactive install path restarts `mode` into iOS before the
/// flow starts. An installed Linux always restarts first. A 64-bit device
/// waiting in m1n1's proxy is installed directly from there (`from_proxy`)
/// unless the caller asked to make room (`--split` / `--access`) or requested a
/// different local `--m1n1` build.
fn install_restarts_running(args: &InstallArgs, mode: orchard_usb::Mode, arm: Option<bool>) -> bool {
    if mode != orchard_usb::Mode::M1n1 {
        return true;
    }
    arm == Some(true) || args.split.is_some() || args.access_route().is_some() || args.m1n1.is_some()
}

/// Takes a device that runs something of ours back to its own iOS before
/// an install, which starts from there (a helper app and kDFU from iOS
/// need iOS; a launch goes to recovery mode instead, linux_running): m1n1's
/// proxy through its restart, the installed system with `sudo systemctl
/// reboot` over SSH. None when it restarts and `what` goes on; else the run
/// ends with why.
fn restart_running(global: &Global, out: &mut Out, usb: &orchard_usb::Device, what: &str) -> Option<ExitCode> {
    if usb.mode == orchard_usb::Mode::M1n1 {
        out.ok(format!("The device waits in m1n1's proxy: restarting it into iOS; {what} goes on from there"));
        orchard_runtime::launcher::restart_at(usb);
        wait_gone(&usb.location, orchard_usb::Mode::M1n1, Duration::from_secs(15));
        return None;
    }
    out.warn(format!("{} is running on it: restarting it into iOS first", orchard_flow::system_name()));
    let failed = |out: &mut Out, why: &str| {
        out.fail(format!("It could not be restarted: {why}"));
        out.sub("Restart it from its menu, then run this again.");
        Some(finish(out, Exit::Failed, "linux-running", why))
    };
    if let Err(why) = restart_linux(global, out.term.tty) {
        return failed(out, &why);
    }
    if !wait_gone(&usb.location, orchard_usb::Mode::Linux, Duration::from_secs(90)) {
        return failed(out, "it did not restart within 90 s");
    }
    out.ok(format!("It restarts; {what} goes on once iOS is up"));
    None
}

/// `sudo systemctl reboot` on the installed system, as the user its install
/// let this computer sign in as. At a terminal sudo may ask for that user's
/// password; without one it must not need it.
fn restart_linux(global: &Global, tty: bool) -> Result<(), String> {
    let cache = orchard_cache::store::Store::open(global.cache.as_deref()).map_err(|e| e.to_string())?.dir().to_owned();
    let reach = orchard_remote::Reach { device: global.selector(None), ..Default::default() };
    let argv = orchard_remote::connect(&cache, &reach).map_err(|e| e.to_string())?;
    let (address, options) = argv.split_last().expect("ssh and its address");
    let mut ssh = std::process::Command::new(&options[0]);
    ssh.args(&options[1..]);
    if tty {
        ssh.arg("-t").arg(address).arg("sudo systemctl reboot");
    } else {
        ssh.arg(address).arg("sudo -n systemctl reboot");
    }
    // The connection drops as the system goes down: no status to trust.
    let status = ssh.status().map_err(|e| format!("ssh: {e}"))?;
    match status.code() {
        Some(0) | Some(255) | None => Ok(()),
        Some(1) if !tty => Err("sudo needs a password; run this at a terminal".into()),
        Some(code) => Err(format!("sudo systemctl reboot ended with status {code}")),
    }
}

/// What a launch that names no device (--ecid, --location) finds on USB:
/// every Apple device, in whatever state it is (iOS, DFU or kDFU, recovery,
/// Pongo, m1n1, a running system).
#[derive(Debug)]
enum OnUsb {
    Nothing,
    One(orchard_usb::Device),
    Several(Vec<orchard_usb::Device>),
}

fn on_usb(listed: &[orchard_usb::Device]) -> OnUsb {
    let mut apple: Vec<orchard_usb::Device> = listed.iter().filter(|d| orchard_usb::apple_device(d)).cloned().collect();
    match apple.len() {
        0 => OnUsb::Nothing,
        1 => OnUsb::One(apple.remove(0)),
        _ => OnUsb::Several(apple),
    }
}

/// A device as the "more than one device" list shows it before any is
/// asked anything: its USB name, what it runs, its port and ECID where USB
/// says it.
fn usb_line(d: &orchard_usb::Device) -> String {
    let name = d.product.clone().filter(|p| !p.is_empty() && !p.starts_with("Apple Mobile Device")).unwrap_or_else(|| "Apple device".into());
    let mode = match d.mode {
        orchard_usb::Mode::Normal => "ios",
        mode => mode.as_str(),
    };
    let mut line = format!("{name} · {mode} · at {}", d.location);
    if let Some(ecid) = &d.identity.ecid {
        line.push_str(&format!(" · ECID {}", orchard_usb::ecid_key(ecid)));
    }
    line
}

/// Before any device is touched or held: the one Apple device a launch
/// that names none is for. Its port names it only for what runs before the
/// flow (a system of ours already running there); the flow then follows it
/// as an install does, by its ECID once it has told it, so a device that
/// comes back at another USB port (kDFU, a restart) is still the one, and
/// another Apple device that shows up stops the run until it is gone. With
/// several on USB the run ends at once, touching none and holding none: it can't
/// know which is meant, and one that left USB for a moment (restarting, or
/// worked on by other work) must not make another the only one.
/// Ok(None): USB can't be listed here; the flow says why.
fn one_device(out: &mut Out, wait: u64, selector: &orchard_device::select::Selector) -> Result<Option<String>, ExitCode> {
    let since = Instant::now();
    let mut connect_said = false;
    // The lone device and since when it has been alone: it counts once it
    // stays so for a moment (a second one may be coming up with it).
    let mut alone: Option<(String, Instant)> = None;
    loop {
        if INTERRUPTS.load(Ordering::SeqCst) > 0 {
            return Err(finish(out, Exit::Interrupted, "interrupted", "Ctrl-C"));
        }
        let listed = match orchard_usb::list() {
            // Of the board named (--device), where one is.
            Ok(listed) => listed.into_iter().filter(|d| selector.matches(d)).collect::<Vec<_>>(),
            Err(_) => return Ok(None),
        };
        match on_usb(&listed) {
            OnUsb::Several(devices) => {
                out.term.live(None);
                // The one shared step: the person chooses where they can.
                match selector.choose(&devices.iter().collect::<Vec<_>>()) {
                    Ok(orchard_device::select::Choice::One(i)) => return Ok(Some(devices[i].location.clone())),
                    Err(e) => return Err(finish(out, Exit::NeedsInput, "several-devices", &e.message)),
                    Ok(_) => {}
                }
                let shown: Vec<_> = devices
                    .iter()
                    .map(|d| json!({"name": d.product, "mode": d.mode.as_str(), "location": d.location, "ecid": d.identity.ecid.as_deref().map(orchard_usb::ecid_key)}))
                    .collect();
                out.event(json!({"event": "needs", "action": "name-device", "devices": shown}));
                out.warn(orchard_flow::SEVERAL_TITLE);
                for d in &devices {
                    out.sub(usb_line(d));
                }
                out.sub("Orchard can't tell which one is meant, so it touches none of them.");
                out.sub("Name it: orchard launch --device BOARD or --ecid ECID (orchard devices lists them; --location works too), or unplug the others and run this again.");
                return Err(finish(out, Exit::NeedsInput, "several-devices", "more than one device connected; name one with --ecid"));
            }
            OnUsb::One(d) => match &alone {
                Some((at, from)) if *at == d.location && from.elapsed() >= Duration::from_secs(1) => return Ok(Some(d.location)),
                Some((at, _)) if *at == d.location => {}
                _ => alone = Some((d.location, Instant::now())),
            },
            OnUsb::Nothing => {
                alone = None;
                if !connect_said && since.elapsed() > Duration::from_millis(1500) {
                    connect_said = true;
                    out.event(json!({"event": "needs", "action": "connect"}));
                    out.term.blank();
                    out.heading("Connect your device", None);
                    out.sub("Plug your iPad or iPhone into this computer with a USB cable. Then unlock it and tap Trust.");
                    out.term.live_restart(vec![s("Looking for a device", SUB)]);
                }
                if wait > 0 && since.elapsed() > Duration::from_secs(wait) {
                    out.fail("No device showed up in time");
                    return Err(finish(out, Exit::NoDevice, "timeout", "no device"));
                }
            }
        }
        out.term.tick();
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub fn launch(global: &Global, args: &LaunchArgs) -> ExitCode {
    if let Some(file) = &args.disk {
        return super::disk_launch::launch(global, args, file.as_deref());
    }
    // A person at the terminal goes step by step, on the flow's one loop;
    // a script, --json, --list and a start from m1n1's proxy go on here.
    if super::term::interactive() && !global.json && !args.list && !args.from_proxy {
        return super::flow_loop::launch(global, args);
    }
    let mut out = Out { term: Term::new(args.log.as_deref()), json: global.json };
    if let Err(e) = args.kdfu.apply() {
        out.fail(&e);
        return finish(&mut out, Exit::Usage, "usage", &e);
    }
    out.term.line(vec![s("Orchard", TITLE)]);
    // No device named: the one on USB, found before any is touched. Its
    // port names it for the checks before the flow.
    let named = global;
    let pinned;
    let global = if args.demo.is_some() || global.device.ecid.is_some() || global.device.location.is_some() {
        global
    } else {
        catch_interrupts();
        let found = one_device(&mut out, args.wait, &global.selector(None));
        // Ctrl-C works as before for what follows until the flow starts.
        // SAFETY: restores the default disposition.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
        match found {
            Err(code) => return code,
            Ok(None) => global,
            Ok(Some(location)) => {
                out.term.live(None);
                out.muted(format!("One device is connected (at {location}): this run works on it alone."));
                out.event(json!({"event": "device", "location": location}));
                pinned = Global {
                    json: global.json,
                    data: global.data.clone(),
                    cache: global.cache.clone(),
                    device: crate::args::DeviceArgs { board: global.device.board.clone(), ecid: None, location: Some(location) },
                };
                &pinned
            }
        }
    };
    if args.from_proxy {
        if let Some(code) = launch_connected(global, args, &mut out) {
            return code;
        }
    } else if let Some(usb) = args.demo.is_none().then(|| running_ours(global)).flatten() {
        // Started already, or parked in m1n1's proxy by a start that ended
        // there: go on from it, or take it back to iOS (m1n1) or recovery
        // mode (the installed system) and go on from there.
        let ended = match usb.mode {
            orchard_usb::Mode::M1n1 => parked(args, &mut out, &usb),
            _ => linux_running(args, &mut out),
        };
        if let Some(code) = ended {
            return code;
        }
    }
    catch_interrupts();
    let restart_linux = restarts_linux(args);
    // The flow: only what the person named (--ecid, --location), never the
    // port the lone device was found at. With none named the driver follows
    // the device as an install's does (its target, by its ECID across USB
    // ports), so a device that comes back elsewhere is not left behind.
    let global = named;
    let (handle, rx) = match start(App::Launcher, global, args.index.as_deref().map(index_for), None, args.boot.as_deref().or(args.short.route()), args.busy_cpu, args.m1n1.as_deref(), None, None, None, args.demo.is_some(), orchard_flow::Options { restart_linux, wait_for_start: true, ..Default::default() }) {
        Ok(h) => h,
        Err(e) => {
            out.fail(format!("Couldn't start: {e}"));
            return finish(&mut out, Exit::Failed, "start", &e);
        }
    };
    let send = |e: Event| {
        let _ = handle.events.send(e);
    };
    if args.list || args.entry.is_some() {
        // Also with one system installed: --list starts nothing, and --entry
        // starts only the entry it names.
        send(Event::AskEntry);
    }
    if let Ok(Some(options)) = flow_options(None, args.boot.as_deref().or(args.short.route()), &args.tool, None, args.busy_cpu, !args.kdfu.no_kloader) {
        send(Event::SetOptions(orchard_flow::Options { restart_linux, ..options }));
    }
    let mut shared = Shared::new(App::Launcher, args.wait, global);
    let mut chosen = false;
    // The chosen entry's name as the list showed it, for "Starting …".
    let mut started: Option<String> = None;
    // Since when the device is waited for in pwned DFU mode, and how long.
    let mut pwned_since = None;
    let pwned_wait = orchard_runtime::flags::pwned_dfu_wait();
    loop {
        out.term.tick();
        shared.tick(&mut out);
        for event in shared.keys(&mut out) {
            send(event);
        }
        let flow = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(flow) => Some(flow),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return finish(&mut out, Exit::Failed, "driver", "the launcher stopped"),
        };
        if INTERRUPTS.load(Ordering::SeqCst) > 0 {
            return finish(&mut out, Exit::Interrupted, "interrupted", "Ctrl-C");
        }
        if shared.last == "wait-pwned" && pwned_since.is_some_and(|since: Instant| since.elapsed() >= pwned_wait) {
            return not_pwned(&mut out);
        }
        let Some(flow) = flow else {
            if let Some(code) = idle(&mut out, &shared.last, &mut shared.waiting, args.wait, None, None) {
                return code;
            }
            continue;
        };
        let first = match shared.see(&mut out, &flow) {
            Next::Skip => continue,
            Next::Exit(code) => return code,
            Next::Go { first } => first,
        };
        match &flow.state {
            State::UsbAccessNeeded => {
                if first {
                    out.warn("This computer needs to allow USB access for the device. Approving it asks for your password.");
                    send(Event::Continue);
                }
            }
            State::Found { device, mode, restart, .. } if orchard_flow::rules::found(App::Launcher, &flow.options, device, *mode, *restart).can_continue => {
                if first {
                    out.term.live(None);
                    out.ok(format!("{} {}", device.name, found_in(*mode)));
                    // On to the round's DFU steps: the restart into
                    // recovery mode waits there for Enter (running the
                    // command is no go-ahead for it).
                    send(Event::Continue);
                }
            }
            State::Launching { .. } => shared.starting(&mut out, &flow, first),
            State::Restarting { slow, .. } => shared.restarting(&mut out, *slow, first),
            // Getting there is the person's: launch only waits, up to
            // ORCHARD_PWNED_DFU_SECONDS, or not at all with --no-wait.
            State::EnteringKdfu { .. } | State::KdfuPassword { .. } => {
                if let Some(code) = shared.kdfu(&mut out, &flow.state, &flow.start_log, first, &send) {
                    return code;
                }
            }
            State::WaitPwned { .. } => {
                if first {
                    out.term.live(None);
                    out.event(json!({"event": "needs", "action": "pwned-dfu"}));
                    if args.no_wait {
                        return not_pwned(&mut out);
                    }
                    out.sub("Waiting for the device in pwned DFU mode");
                    pwned_since = Some(Instant::now());
                }
            }
            // A board that enters kDFU from its own iOS would only go round
            // again (kloader, kDFU, the same failure): the run ends with the
            // reason, the device back in iOS where Orchard can take it there.
            State::DfuAgain { device, why: Again::Retry | Again::RetryPrepare, .. } if device.routes.kdfu => {
                out.term.live(None);
                let why = flow.start_problem.clone().unwrap_or_else(|| "the start did not finish".into());
                out.fail(format!("Starting {} didn't work", orchard_flow::system_name()));
                out.sub(&why);
                match back_to_ios(global, &device.id.0) {
                    Some(said) => out.sub(said),
                    None => out.sub(format!("Restart it normally: {}.", orchard_flow::restart_steps(device.sequence))),
                }
                return finish(&mut out, Exit::Failed, "start-failed", &why);
            }
            State::DfuAgain { device, why, .. } => shared.dfu_again(&mut out, &flow, device, *why, "", args.wait, first),
            State::ChooseEntry { entries, selected, .. } if !chosen => {
                let index = match choose_entry(&mut out, args, entries, *selected) {
                    Ok(index) => index,
                    Err(status) => {
                        // --list leaves it in m1n1 (a launch goes on from
                        // there); anything else takes it back to its system.
                        if !args.list {
                            handle.leave_m1n1();
                        }
                        return status;
                    }
                };
                chosen = true;
                started = entry_labels(entries).get(index).cloned();
                send(Event::SelectEntry(index));
                send(Event::Continue);
            }
            State::NothingInstalled { .. } => {
                out.term.live(None);
                out.term.blank();
                out.fail(orchard_flow::for_device("Nothing to start on this iPad"));
                out.sub("No installed system was found on it. Install one first.");
                return finish(&mut out, Exit::Failed, "nothing-installed", "no installed system");
            }
            State::Starting { title, .. } => {
                if first {
                    let name = started.clone().unwrap_or_else(|| bare_title(title));
                    out.term.live_restart(vec![s(cut_end(&format!("Starting {name}"), width(&out).unwrap_or(usize::MAX)), FG)]);
                }
                if flow.entry_started {
                    out.term.live(None);
                    if flow.picker {
                        out.event(json!({"event": "done", "picker": true}));
                        out.ok(orchard_flow::for_device("Choose a system on your iPad"));
                        out.sub("The volume keys choose, power starts.");
                        return finish(&mut out, Exit::Done, "done", "");
                    }
                    out.event(json!({"event": "done", "started": title}));
                    let w = width(&out);
                    say_starting(&mut out, &started.clone().unwrap_or_else(|| bare_title(title)), w);
                    return finish(&mut out, Exit::Done, "done", "");
                }
            }
            _ => {}
        }
    }
}

/// After a failed start on a board that enters kDFU from its own iOS: takes
/// the device, where it waits in m1n1's proxy or in iBoot's recovery mode,
/// back to iOS, and says so. None where it is somewhere else (iOS already,
/// or a mode only the buttons leave).
pub(super) fn back_to_ios(global: &Global, ecid: &str) -> Option<&'static str> {
    use orchard_usb::Mode;
    let listed = orchard_usb::list().ok()?;
    let mut selector = global.selector(None);
    if selector.ecid.is_none() && selector.location.is_none() {
        selector.ecid = Some(ecid.to_owned());
    }
    let device = listed.iter().find(|d| selector.matches(d)).or_else(|| match &listed.iter().filter(|d| orchard_usb::apple_device(d)).collect::<Vec<_>>()[..] {
        [one] => Some(*one),
        _ => None,
    })?;
    match device.mode {
        Mode::Normal => Some("It is back in iOS."),
        Mode::M1n1 => {
            orchard_runtime::launcher::restart_at(device);
            Some("It restarts into iOS.")
        }
        Mode::Recovery => {
            let mut session = orchard_device::session::Session::start(orchard_usb::Host, &orchard_device::select::Selector { location: Some(device.location.clone()), ..Default::default() }, None).ok()?;
            let mut recovery = session.recovery().ok()?;
            recovery.command("reboot", Duration::from_secs(5)).ok()?;
            Some("It restarts into iOS.")
        }
        _ => None,
    }
}

/// `orchard dfu enter`: the launcher's way into DFU mode (iOS into recovery
/// mode by itself, then the guided button steps), ending there without
/// starting anything.
pub fn dfu_enter(global: &Global, wait: u64) -> ExitCode {
    guide_to_dfu(global, wait, true).1
}

/// The guided way into DFU mode; true when the device got there. A board
/// that enters kDFU from its own jailbroken iOS goes there as install and
/// launch take it (kloader over SSH), unless `kloader` is off.
pub(crate) fn guide_to_dfu(global: &Global, wait: u64, kloader: bool) -> (bool, ExitCode) {
    let mut out = Out { term: Term::new(None), json: global.json };
    catch_interrupts();
    let (handle, rx) = match start(App::Launcher, global, None, None, None, false, None, None, None, None, false, orchard_flow::Options { stop_in_dfu: true, kloader, wait_for_start: true, ..Default::default() }) {
        Ok(h) => h,
        Err(e) => {
            out.fail(format!("Couldn't start: {e}"));
            return (false, finish(&mut out, Exit::Failed, "start", &e));
        }
    };
    out.term.line(vec![s("Orchard", TITLE)]);
    let send = |e: Event| {
        let _ = handle.events.send(e);
    };
    let mut shared = Shared::new(App::Launcher, wait, global);
    loop {
        out.term.tick();
        shared.tick(&mut out);
        for event in shared.keys(&mut out) {
            send(event);
        }
        let flow = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(flow) => Some(flow),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return (false, finish(&mut out, Exit::Failed, "driver", "the launcher stopped")),
        };
        if INTERRUPTS.load(Ordering::SeqCst) > 0 {
            return (false, finish(&mut out, Exit::Interrupted, "interrupted", "Ctrl-C"));
        }
        let Some(flow) = flow else {
            if let Some(code) = idle(&mut out, &shared.last, &mut shared.waiting, wait, None, None) {
                return (false, code);
            }
            continue;
        };
        let first = match shared.see(&mut out, &flow) {
            Next::Skip => continue,
            Next::Exit(code) => return (false, code),
            Next::Go { first } => first,
        };
        match &flow.state {
            State::UsbAccessNeeded => {
                if first {
                    out.warn("This computer needs to allow USB access for the device. Approving it asks for your password.");
                    send(Event::Continue);
                }
            }
            State::Found { device, mode: UsbMode::Dfu | UsbMode::PwnedDfu, .. } => {
                out.term.live(None);
                out.event(json!({"event": "done", "dfu": device.name}));
                out.ok(format!("{} in DFU mode", device.name));
                return (true, finish(&mut out, Exit::Done, "done", ""));
            }
            State::Found { device, mode, restart, .. } if orchard_flow::rules::found(App::Launcher, &flow.options, device, *mode, *restart).can_continue => {
                if first {
                    out.term.live(None);
                    out.ok(format!("{} {}", device.name, found_in(*mode)));
                    send(Event::Continue);
                }
            }
            State::Restarting { slow, .. } => shared.restarting(&mut out, *slow, first),
            State::DfuAgain { device, why, .. } => shared.dfu_again(&mut out, &flow, device, *why, "", wait, first),
            State::EnteringKdfu { .. } | State::KdfuPassword { .. } => {
                if let Some(code) = shared.kdfu(&mut out, &flow.state, &flow.start_log, first, &send) {
                    return (false, code);
                }
            }
            _ => {}
        }
    }
}

/// The device did not come in pwned DFU mode, or was not waited for.
fn not_pwned(out: &mut Out) -> ExitCode {
    out.fail("The device is not in pwned DFU mode");
    out.sub("Put it in pwned DFU mode, then run this again.");
    finish(out, Exit::NeedsInput, "needs-input", "pwned-dfu")
}

/// The record of an installed system: its release and the kernel package it
/// got (none where the platform layer's own files went in).
fn installed_record(name: &str, version: &str, kernel: Option<&orchard_runtime::kernel_package::Package>) -> Value {
    json!({
        "release": {"name": name, "version": version},
        "kernel_package": kernel.map(|k| json!({"name": k.name, "version": k.version})),
    })
}

#[cfg(test)]
mod demo_tests {
    /// `--demo` with `--kernel` or the install tools of a checkout starts
    /// no build: only a real run builds them before its first step.
    #[test]
    fn a_demo_builds_nothing() {
        for (kernel, tools) in [(true, false), (false, true), (true, true)] {
            assert!(!super::builds_first(true, kernel, tools));
            assert!(super::builds_first(false, kernel, tools));
        }
        assert!(!super::builds_first(false, false, false));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_install_records_its_kernel_package_next_to_its_release() {
        let package = orchard_runtime::kernel_package::Package {
            name: "linux-orchard-dev-apple-16k".into(),
            base: "pacman".into(),
            file: "linux-orchard-dev-apple-16k-20261213.0949-1-aarch64.pkg.tar.zst".into(),
            version: "20261213.0949-1".into(),
            sha256: "ab".into(),
            bytes: 7,
            url: "https://example/x".into(),
        };
        let record = installed_record("omarchy-a-dev", "0.5.0", Some(&package));
        assert_eq!(record["release"], json!({"name": "omarchy-a-dev", "version": "0.5.0"}));
        assert_eq!(record["kernel_package"], json!({"name": "linux-orchard-dev-apple-16k", "version": "20261213.0949-1"}));
        // A layer built on this computer installs its files, no package.
        assert_eq!(installed_record("omarchy-a", "0.4.10", None)["kernel_package"], Value::Null);
    }

    use super::*;

    fn install_args(given: &[&str]) -> Option<InstallArgs> {
        use clap::Parser;
        match crate::args::Cli::try_parse_from([&["orchard", "install"], given].concat()).map(|cli| cli.command) {
            Ok(crate::args::Command::Install(args)) => Some(args),
            _ => None,
        }
    }

    fn launch_args(given: &[&str]) -> Option<LaunchArgs> {
        use clap::Parser;
        match crate::args::Cli::try_parse_from([&["orchard", "launch"], given].concat()).map(|cli| cli.command) {
            Ok(crate::args::Command::Launch(args)) => Some(args),
            _ => None,
        }
    }

    fn entries() -> Vec<orchard_flow::Entry> {
        let entry = |id: &str, title: &str, kernel: &str, default| orchard_flow::Entry { id: id.into(), title: title.into(), kernel: kernel.into(), default };
        vec![
            entry("omarchy-a-7.3.0-rc1-orchard-apple-16k", "Omarchy A", "7.3.0-rc1-orchard-apple-16k", true),
            // As `orchard kernel add` writes a dev kernel's entry.
            entry("dev-omarchy-a-7.3.0-rc1-dev-flip2-orchard-apple-16k", "Omarchy A (7.3.0-rc1-dev-flip2-orchard-apple-16k)", "7.3.0-rc1-dev-flip2-orchard-apple-16k", false),
        ]
    }

    #[test]
    fn a_plain_launch_starts_the_default_entry_without_a_menu() {
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let mut listed = entries();
        listed.swap(0, 1);
        // The default (m1n1's), wherever it is in the list, even at a terminal.
        assert_eq!(choose_entry(&mut out, &launch_args(&[]).unwrap(), &listed, 0).ok(), Some(1));
        assert!(!screen.take().contains("Choose a system"));
        // --entry ID stays as it is.
        assert_eq!(choose_entry(&mut out, &launch_args(&["--entry", "dev-omarchy-a-7.3.0-rc1-dev-flip2-orchard-apple-16k"]).unwrap(), &listed, 0).ok(), Some(0));
    }

    #[test]
    fn without_a_default_entry_the_menu_shows() {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            return; // the menu would wait for keys here
        }
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let listed: Vec<_> = entries().into_iter().map(|e| orchard_flow::Entry { default: false, ..e }).collect();
        // No keys to answer it: left, nothing starts.
        assert!(choose_entry(&mut out, &launch_args(&[]).unwrap(), &listed, 0).is_err());
        assert!(screen.take().contains("Choose a system"));
    }

    fn lines(entries: &[orchard_flow::Entry], ids: bool, indent: usize, width: Option<usize>) -> Vec<String> {
        entry_cells(entries, ids, indent, width).into_iter().map(|cells| " ".repeat(indent) + &cells.concat()).collect()
    }

    #[test]
    fn the_entry_list_is_aligned_and_says_each_thing_once() {
        // The title once, the dev entry told apart by its release's own
        // word, the release in its column, the default marked apart.
        assert_eq!(entry_labels(&entries()), ["Omarchy A", "Omarchy A dev-flip2"]);
        assert_eq!(
            lines(&entries(), false, 4, None),
            ["    Omarchy A             7.3.0-rc1-orchard-apple-16k             (default)", "    Omarchy A dev-flip2   7.3.0-rc1-dev-flip2-orchard-apple-16k"]
        );
        // --list: the ID first, for --entry ID; it carries the release, so
        // no column repeats it.
        assert_eq!(
            lines(&entries(), true, 2, None),
            [
                "  omarchy-a-7.3.0-rc1-orchard-apple-16k                 Omarchy A             (default)",
                "  dev-omarchy-a-7.3.0-rc1-dev-flip2-orchard-apple-16k   Omarchy A dev-flip2"
            ]
        );
        // IDs without it: the release column is there.
        let short: Vec<_> = entries().into_iter().enumerate().map(|(i, e)| orchard_flow::Entry { id: format!("e{i}"), ..e }).collect();
        assert_eq!(lines(&short, true, 2, None)[0], "  e0   Omarchy A             7.3.0-rc1-orchard-apple-16k             (default)");
        // Two entries that would read the same: told apart by ID.
        let same: Vec<_> = short.into_iter().map(|e| orchard_flow::Entry { kernel: "7.3.0".into(), title: "Omarchy A".into(), ..e }).collect();
        assert_eq!(entry_labels(&same), ["Omarchy A (e0)", "Omarchy A (e1)"]);
        // Titles of their own stay as they are.
        let apart = vec![orchard_flow::Entry { title: "Other".into(), ..entries().remove(1) }, entries().remove(0)];
        assert_eq!(entry_labels(&apart), ["Other", "Omarchy A"]);
    }

    #[test]
    fn nothing_the_launch_lists_is_wider_than_the_terminal() {
        for width in [80, 60] {
            for (ids, indent) in [(false, 4), (true, 2)] {
                let shown = lines(&entries(), ids, indent, Some(width));
                for line in &shown {
                    assert!(line.chars().count() <= width, "{width}: {line:?}");
                }
                // The default still says so, the dev entry still has its word.
                assert!(shown[0].ends_with("   (default)"), "{shown:?}");
                if !ids {
                    let at = |line: &String| line.find("7.3.0").map(|b| line[..b].chars().count()).unwrap();
                    assert_eq!(at(&shown[0]), at(&shown[1]), "{shown:?}");
                    assert!(shown[1].contains("Omarchy A dev-flip2   "), "{shown:?}");
                }
            }
            let screen = Screen::default();
            let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
            say_starting(&mut out, &entry_labels(&entries())[1], Some(width));
            let said = screen.take();
            assert!(said.contains("Starting Omarchy A dev-flip2"), "{said:?}");
            assert!(!said.contains("7.3.0"), "{said:?}");
            for line in said.lines() {
                assert!(line.trim_start_matches(['\r', '\x1b', '[', '2', 'K']).chars().count() <= width, "{width}: {line:?}");
            }
        }
        // At 60 the release is cut in the middle, its start and end kept.
        let long = vec![orchard_flow::Entry { kernel: "7.3.0-rc1-dev-flip2-orchard-apple-16k-and-more-words".into(), ..entries().remove(1) }];
        let shown = lines(&long, false, 4, Some(60));
        assert!(shown[0].contains("7.3.0-rc1") && shown[0].contains("…") && shown[0].chars().count() <= 60, "{shown:?}");
        assert_eq!(cut_middle("7.3.0-rc1-dev-flip2-orchard-apple-16k", 29), "7.3.0-rc1-dev-flip2…apple-16k");
        assert_eq!(bare_title("Omarchy A (7.3.0-rc1-dev-flip2-orchard-apple-16k)"), "Omarchy A");
        assert_eq!(bare_title("Omarchy A"), "Omarchy A");
    }

    #[test]
    fn a_launch_of_another_entry_leaves_the_running_system_to_the_flow() {
        // --entry or --list: no restart into iOS here; the flow restarts it
        // into recovery mode (and shows the buttons where it can't).
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        for given in [&["--entry", "2"][..], &["--list"]] {
            let args = launch_args(given).unwrap();
            assert!(restarts_linux(&args));
            assert!(linux_running(&args, &mut out).is_none());
        }
        assert!(!screen.take().contains("iOS"));
        // A plain launch: it runs already, nothing restarts.
        let args = launch_args(&[]).unwrap();
        assert!(!restarts_linux(&args));
        assert!(linux_running(&args, &mut out).is_some());
        assert!(screen.take().contains("is running on it already"));
    }

    #[test]
    fn a_device_in_the_proxy_can_restart_with_another_m1n1() {
        let args = launch_args(&["--from-proxy", "--m1n1", "m1n1.macho"]).unwrap();
        assert!(args.from_proxy && args.m1n1.is_some());
        assert!(launch_args(&["--from-proxy", "--index", "omarchy-a"]).is_some());
        assert!(launch_args(&["--index", "omarchy-a", "--m1n1", "m"]).is_none(), "one m1n1 or the other");
        assert!(launch_args(&["--from-proxy", "--ibss"]).is_none(), "the proxy is past the boot route");
        // The folder ios-kloader/build.sh built kloader into.
        assert!(launch_args(&["--kloader", "bin/ios-kloader"]).is_some());
    }

    #[test]
    fn install_keeps_a_64bit_m1n1_proxy_when_not_resizing() {
        use orchard_usb::Mode;
        let plain = install_args(&["omarchy-a"]).unwrap();
        let no_split = install_args(&["omarchy-a", "--no-split"]).unwrap();
        assert!(!install_restarts_running(&plain, Mode::M1n1, None));
        assert!(!install_restarts_running(&plain, Mode::M1n1, Some(false)));
        assert!(!install_restarts_running(&no_split, Mode::M1n1, Some(false)));
        // 32-bit boards, resize requests, explicit --m1n1, or installed Linux still restart.
        assert!(install_restarts_running(&no_split, Mode::M1n1, Some(true)));
        assert!(install_restarts_running(&install_args(&["omarchy-a", "--split"]).unwrap(), Mode::M1n1, Some(false)));
        assert!(install_restarts_running(&install_args(&["omarchy-a", "--ramdisk"]).unwrap(), Mode::M1n1, Some(false)));
        assert!(install_restarts_running(&install_args(&["omarchy-a", "--no-split", "--m1n1", "m1n1.bin"]).unwrap(), Mode::M1n1, Some(false)));
        assert!(install_restarts_running(&no_split, Mode::Linux, Some(false)));
    }

    #[test]
    fn a_kernel_tree_is_given_with_the_release_and_optionally_its_board() {
        // --device is the shared device flag: the board, for every command.
        let board = |given: &[&str]| {
            use clap::Parser;
            crate::args::Cli::try_parse_from([&["orchard", "install"], given].concat()).ok().and_then(|cli| cli.global.device.board)
        };
        let args = install_args(&["omarchy-a", "--kernel", "linux", "--device", "n841", "--m1n1", "m1n1.macho"]).unwrap();
        assert_eq!(args.kernel.as_deref(), Some(Path::new("linux")));
        assert_eq!(board(&["omarchy-a", "--kernel", "linux", "--device", "n841"]).as_deref(), Some("n841"));
        let args = install_args(&["omarchy-a", "--kernel", "linux"]).unwrap();
        assert_eq!((args.kernel.is_some(), board(&["omarchy-a", "--kernel", "linux"])), (true, None));
        assert!(install_args(&["omarchy-a"]).unwrap().kernel.is_none());
        // Alone, the board is the one device the run is for.
        assert_eq!(board(&["omarchy-a", "--disk", "--device", "tank"]).as_deref(), Some("tank"));
        // A scripted device installs no kernel.
        assert!(install_args(&["omarchy-a", "--kernel", "linux", "--demo"]).is_none());
        // Install tools from a checkout, for a named board, without a kernel.
        let args = install_args(&["omarchy-a", "--install-tools", "checkout", "--device", "n42"]).unwrap();
        assert_eq!((args.install_tools, board(&["omarchy-a", "--install-tools", "checkout", "--device", "n42"]).as_deref()), (Some(ToolsFrom::Checkout), Some("n42")));
        assert_eq!(install_args(&["omarchy-a", "--kernel", "linux", "--install-tools", "published"]).unwrap().install_tools, Some(ToolsFrom::Published));
        assert!(install_args(&["omarchy-a", "--install-tools", "local"]).is_none());
        assert!(install_args(&["omarchy-a", "--install-tools", "checkout", "--demo"]).is_none());
    }

    #[test]
    fn install_tools_come_from_a_checkout_only_when_it_is_one_and_never_fall_back() {
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(checkout.path().join("producers")).unwrap();
        std::fs::write(checkout.path().join("producers/platforms_index.py"), "").unwrap();
        std::fs::create_dir(checkout.path().join(".git")).unwrap();
        let copy = tempfile::tempdir().unwrap();
        let (checkout, copy) = (Some(checkout.path()), Some(copy.path()));
        use ToolsFrom::{Checkout, Published};
        // Not asked: a kernel installed with a checkout's recipes takes its tools too …
        assert_eq!(install_tools_from(None, true, checkout), Ok(Checkout));
        // … but neither a release alone nor a kernel with a dev build's recipes.
        assert_eq!(install_tools_from(None, false, checkout), Ok(Published));
        assert_eq!(install_tools_from(None, true, copy), Ok(Published));
        assert_eq!(install_tools_from(None, true, None), Ok(Published));
        // Asked: as asked, with or without a kernel.
        assert_eq!(install_tools_from(Some(Checkout), false, checkout), Ok(Checkout));
        assert_eq!(install_tools_from(Some(Published), true, checkout), Ok(Published));
        // A checkout asked for that the data isn't is an error, not the published tools.
        assert!(install_tools_from(Some(Checkout), true, copy).unwrap_err().contains("not an orchard git checkout"));
        assert!(install_tools_from(Some(Checkout), false, None).unwrap_err().contains("ORCHARD_DATA"));
    }

    /// What the terminal was given, shared with the test.
    #[derive(Clone, Default)]
    struct Screen(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Screen {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Screen {
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
        }
    }

    #[test]
    fn a_stalled_start_while_typing_shows_above_the_question_and_keeps_what_was_typed() {
        use orchard_flow::{Account, Device, DeviceId, Model, OsVersion, Routes, Support};
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let cli = <crate::args::Cli as clap::Parser>::try_parse_from(["orchard", "install", "omarchy-a"]).unwrap();
        let mut shared = Shared::new(App::Installer, 0, &cli.global);
        let device = Device { id: DeviceId("e".into()), board: "j71b".into(), name: "iPad".into(), model: Model::IpadHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: false, a11: false, passcode: None, whole_device: false };
        let account = Flow { state: State::CreateAccount { device: device.clone(), account: Account::default(), env: None, erase_approved: false, slow: false }, ..Flow::new() };
        shared.see(&mut out, &account);
        out.term.open_prompt(vec![s("  Password           ", SUB)], true);
        for &b in b"abc" {
            assert!(!out.term.prompt_key(b));
        }
        screen.take();
        // palera1n stalls: the hint above, the bell, the question again with its dots.
        let stalled = Flow { boot_stalled: true, ..account.clone() };
        assert!(matches!(follow_flow(&mut out, &mut shared, &stalled), Follow::Go));
        let shown = screen.take();
        let hint = shown.find("! Reconnect the cable at your ").expect(&shown);
        let bell = shown.find('\x07').expect(&shown);
        assert!(shown.starts_with("\r\x1b[2K"), "{shown:?}");
        assert!(hint < bell && shown.replace('\x07', "").ends_with("\n  Password           •••"), "{shown:?}");
        // Once: the same stall again says nothing.
        assert!(matches!(follow_flow(&mut out, &mut shared, &stalled), Follow::Go));
        assert_eq!(screen.take(), "");
        assert!(out.term.prompt_key(b'\r'));
        assert_eq!(out.term.close_prompt(true), "abc");
        // Starting it didn't work: the question gives way to DFU mode again.
        out.term.open_prompt(vec![s("  Password           ", SUB)], true);
        let failed = orchard_flow::step(App::Installer, account, Event::ChainFailed("palera1n: Unable to perform checkm8".into())).0;
        assert!(matches!(follow_flow(&mut out, &mut shared, &failed), Follow::Left));
        assert_eq!(out.term.close_prompt(false), "");
        assert!(screen.take().ends_with("\r\x1b[2K"));
    }

    #[test]
    fn a_device_another_orchard_holds_ends_the_run_with_the_refusal_on_screen() {
        use orchard_flow::{Device, DeviceId, Model, OsVersion, Routes, Support};
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let cli = <crate::args::Cli as clap::Parser>::try_parse_from(["orchard", "launch"]).unwrap();
        let mut shared = Shared::new(App::Launcher, 900, &cli.global);
        let device = Device { id: DeviceId("e".into()), board: "n71".into(), name: "iPhone 6s".into(), model: Model::IphoneHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: false, a11: false, passcode: None, whole_device: false };
        let found = Flow { state: State::Found { device, mode: UsbMode::Normal, confirm_skip: false, restart: false }, ..Flow::new() };
        let refusal = "the device at 3-3 is in use by another orchard (pid 3810109: orchard launch)\nwait for it to finish, or stop it";
        let refused = orchard_flow::step(App::Launcher, found, Event::LockRefused(Some(refusal.into()))).0;
        assert!(matches!(shared.see(&mut out, &refused), Next::Exit(_)));
        let shown = screen.take();
        assert!(shown.contains("✕ the device at 3-3 is in use by another orchard (pid 3810109: orchard launch)"), "{shown:?}");
        assert!(shown.contains("  wait for it to finish, or stop it"), "{shown:?}");
        // Nothing of the way into DFU mode.
        assert!(!shown.contains("DFU") && !shown.contains("recovery"), "{shown:?}");
    }

    #[test]
    fn the_end_says_what_a_restart_does_with_and_without_ipados() {
        let said = |whole_ipad: bool| {
            let screen = Screen::default();
            let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
            starting_again(&mut out, "Omarchy A", whole_ipad);
            screen.take()
        };
        let (kept, erased) = (said(false), said(true));
        assert!(kept.contains(" as usual. To start Omarchy A,") && !kept.contains("recovery mode"), "{kept:?}");
        assert!(erased.contains(" in recovery mode after a restart. To start Omarchy A,") && !erased.contains("as usual"), "{erased:?}");
        assert!(kept.contains("orchard launch") && erased.contains("orchard launch"));
    }

    #[test]
    fn dfu_enter_from_linux_restarts_it_and_shows_the_buttons_where_that_fails() {
        use orchard_flow::{Device, DeviceId, Model, OsVersion, Routes, Support};
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let cli = <crate::args::Cli as clap::Parser>::try_parse_from(["orchard", "dfu", "enter"]).unwrap();
        let mut shared = Shared::new(App::Launcher, 0, &cli.global);
        let device = Device { id: DeviceId("e".into()), board: "j71b".into(), name: "iPad 6".into(), model: Model::IpadHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: false, a11: false, passcode: None, whole_device: false };
        let round = Flow {
            state: State::DfuAgain { device: device.clone(), why: Again::Install, seen: Some(UsbMode::Installed), recovery: None, again: false, awaits_start: false, by_hand: false, started: false },
            ..Flow::new()
        };
        shared.dfu_again(&mut out, &round, &device, Again::Install, "", 0, true);
        let shown = screen.take();
        // Orchard restarts it: no "restart it normally" for Linux.
        assert!(!shown.contains("Restart your"), "{shown:?}");
        let failed = Flow { enter_problem: Some("sudo on the device asks for a password".into()), ..round };
        shared.dfu_again(&mut out, &failed, &device, Again::Install, "", 0, false);
        let shown = screen.take();
        assert!(shown.contains("couldn't restart it into recovery mode: sudo on the device asks for a password"), "{shown:?}");
        assert!(shown.contains("Hold Home and Power together"), "{shown:?}");
        assert!(!shown.contains("Trust"), "{shown:?}");
        assert!(shared.waiting.dfu);
        // Said once.
        shared.dfu_again(&mut out, &failed, &device, Again::Install, "", 0, false);
        assert!(!screen.take().contains("couldn't restart"));
    }

    #[test]
    fn a_round_in_ios_waits_for_enter_and_takes_dfu_mode_by_hand_meanwhile() {
        use orchard_flow::{Device, DeviceId, Model, OsVersion, Routes, Support};
        let device = Device { id: DeviceId("e".into()), board: "j71b".into(), name: "iPad 6".into(), model: Model::IpadHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: false, a11: false, passcode: None, whole_device: false };
        let held = Flow { state: State::DfuAgain { device: device.clone(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: true, by_hand: false, started: false }, ..Flow::new() };
        let cli = <crate::args::Cli as clap::Parser>::try_parse_from(["orchard", "launch"]).unwrap();
        // At a terminal: the DFU steps, and Enter restarts it; nothing before.
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let mut shared = Shared::new(App::Launcher, 0, &cli.global);
        shared.dfu_again(&mut out, &held, &device, Again::Install, "", 0, true);
        let shown = screen.take();
        assert!(shown.contains("in DFU mode\n") && shown.contains("Hold Home and Power together"), "{shown:?}");
        assert!(shown.contains("Press Enter to restart it into recovery mode"), "{shown:?}");
        assert!(!shown.contains("into recovery mode\n"), "{shown:?}");
        assert!(shared.pending.is_empty() && shared.start_key);
        assert_eq!(shared.start_typed(&['x']), None);
        assert_eq!(shared.start_typed(&['\n']), Some(Event::Continue));
        assert_eq!(shared.start_typed(&['\n']), None, "once");
        // Pressed: on its way into recovery mode.
        let sent = Flow { state: State::DfuAgain { device: device.clone(), why: Again::Install, seen: Some(UsbMode::Normal), recovery: None, again: false, awaits_start: false, by_hand: false, started: false }, ..Flow::new() };
        shared.dfu_again(&mut out, &sent, &device, Again::Install, "", 0, false);
        assert!(screen.take().contains("Restarting your"));
        // Back in iOS: the steps and Enter again.
        shared.dfu_again(&mut out, &held, &device, Again::Install, "", 0, false);
        assert!(screen.take().contains("Press Enter to restart it into recovery mode"));
        assert!(shared.start_key);
        // Without a terminal: the steps, nothing restarted, DFU mode by hand.
        let screen = Screen::default();
        let mut term = Term::to(Box::new(screen.clone()));
        term.tty = false;
        let mut out = Out { term, json: false };
        let mut shared = Shared::new(App::Launcher, 0, &cli.global);
        shared.dfu_again(&mut out, &held, &device, Again::Install, "", 0, true);
        let shown = screen.take();
        assert!(shown.contains("Hold Home and Power together") && !shown.contains("Press Enter"), "{shown:?}");
        assert!(shared.pending.is_empty() && !shared.start_key);
        // --yes: Start once, without asking; not again after it didn't go.
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let mut shared = Shared::new(App::Installer, 0, &cli.global);
        shared.yes = true;
        shared.dfu_again(&mut out, &held, &device, Again::Install, "", 0, true);
        assert_eq!(shared.pending, vec![Event::Continue]);
        let refused = Flow { enter_problem: Some("the device is locked".into()), ..held.clone() };
        shared.pending.clear();
        shared.dfu_again(&mut out, &sent, &device, Again::Install, "", 0, false);
        shared.dfu_again(&mut out, &refused, &device, Again::Install, "", 0, false);
        assert!(shared.pending.is_empty() && shared.start_key, "Enter, not --yes, after it didn't go");
    }

    #[test]
    fn a_layer_built_here_is_installed_from_its_file() {
        let layer = orchard_build::layer::Layer {
            platform: "apple-a12".into(),
            boards: vec!["n841".into(), "j210".into()],
            kernel_release: "6.18.0".into(),
            file: PathBuf::from("/cache/work/platform-layer/apple-a12-k/platform-apple-a12.tar.gz"),
            bytes: 40,
            sha256: "ab".repeat(32),
            expanded_bytes: 90,
        };
        let platform = local_platform(&layer);
        assert_eq!((platform.name.as_str(), platform.boards.as_slice()), ("apple-a12", layer.boards.as_slice()));
        assert_eq!(platform.layer.url, "file:///cache/work/platform-layer/apple-a12-k/platform-apple-a12.tar.gz");
        assert_eq!((platform.layer.bytes, platform.layer.expanded_bytes), (40, Some(90)));
        assert_eq!(platform.layer.sha256, layer.sha256);
    }

    fn listed() -> Vec<orchard_runtime::distributions::Distribution> {
        orchard_runtime::distributions::parse(
            r#"
schema = 1
[[distribution]]
id = "omarchy-a"
name = "Omarchy A"
repository = "OrchardLinux/omarchy-a"
channels = [{ name = "stable" }, { name = "dev" }]
[[distribution]]
id = "minimal-linux"
name = "Minimal Linux"
repository = "OrchardLinux/distributions"
channels = [{ name = "stable" }]
"#,
        )
        .unwrap()
    }

    #[test]
    fn a_system_without_a_32_bit_version_says_so_on_a_32_bit_device() {
        let mut list = listed();
        list[1].system.unavailable.armv7 = Some("Fedora has no 32-bit ARM version.".into());
        assert_eq!(unavailable_on(&list[1].system, Some(true)), Some("Fedora has no 32-bit ARM version."));
        assert_eq!(unavailable_on(&list[1].system, None), None);
    }

    #[test]
    fn without_a_system_and_no_one_to_ask_the_names_are_said() {
        assert_eq!(no_system_said(Some(&listed())), "Which system? orchard install NAME: omarchy-a, minimal-linux");
        // No list: what to give instead.
        let unread = "Which system? orchard install NAME (a distribution's name, the URL of its release index, or a file)";
        assert_eq!(no_system_said(None), unread);
        assert_eq!(no_system_said(Some(&[])), unread);
    }

    #[test]
    fn a_script_gets_the_channel_it_names_or_the_first() {
        let channel = |given: &[&str]| which_channel(&install_args(given).unwrap(), given[0], Some(&listed())).unwrap();
        assert_eq!(channel(&["omarchy-a"]), Some(orchard_flow::Channel::Stable));
        assert_eq!(channel(&["omarchy-a", "--channel", "dev"]), Some(orchard_flow::Channel::Dev));
        // Not in the list: the run says so when it starts.
        assert_eq!(channel(&["other"]), None);
    }

    #[test]
    fn what_the_options_get_wrong_is_said_before_anything_is_built() {
        let wrong = |given: &[&str]| answers(&install_args(given).unwrap()).unwrap_err().1;
        assert_eq!(wrong(&["omarchy-a", "--split", "0", "--kernel", "linux"]), "split too small");
        // Above none, the system's release decides (at the split).
        assert!(answers(&install_args(&["omarchy-a", "--split", "1", "--kernel", "linux"]).unwrap()).is_ok());
        // A system's name: orchard's list says where it is (no index here).
        let (index, password, pin) = answers(&install_args(&["omarchy-a", "--kernel", "linux"]).unwrap()).unwrap();
        assert!(index.is_empty() && password.is_none() && pin.is_none());
        let args = install_args(&["omarchy-a", "--channel", "dev"]).unwrap();
        assert_eq!(named_system(&args).as_deref(), Some("omarchy-a"));
        assert_eq!(named_system(&install_args(&["https://x/index.toml"]).unwrap()), None);
        assert!(install_args(&["--channel", "dev"]).is_none(), "--channel goes with a system's name");
        // edge, as Omarchy A names its newest build, is taken as dev is.
        let args = install_args(&["omarchy-a", "--channel", "edge"]).unwrap();
        assert_eq!(args.channel.as_deref().and_then(orchard_flow::Channel::parse), Some(orchard_flow::Channel::Edge));
        // A channel it doesn't have is never another one instead.
        let args = install_args(&["omarchy-a", "--channel", "beta"]).unwrap();
        let refused = which_channel(&args, "omarchy-a", Some(&listed())).unwrap_err();
        assert_eq!((refused.to_string().contains("Omarchy A has no channel beta"), refused.hint.as_deref()), (true, Some("It has: stable, dev")));
    }

    #[test]
    fn sources_become_index_urls() {
        assert_eq!(index_for("omarchy-a"), "https://github.com/OrchardLinux/omarchy-a/releases/latest/download/index.toml");
        assert_eq!(index_for("https://x/index.toml"), "https://x/index.toml");
    }

    #[test]
    fn failed_iphone_install_explains_the_reboot_and_retry() {
        let (phase, message) = IosReturn::Waiting.step();
        assert_eq!(phase, "waiting-for-ios");
        assert_eq!(message, "The iPhone saves its flash state and restarts into iOS by itself (about 2 minutes). Run the install again when it is back in iOS.");
        assert!(PARTLY_WRITTEN.contains("Linux partition is only partly written"));
    }

    #[test]
    fn ios_wait_reports_the_same_phone_or_times_out() {
        use orchard_flow::DeviceId;
        let id = DeviceId("123".into());
        let (tx, rx) = mpsc::channel();
        let seen = |id: &str, mode| {
            let mut flow = Flow::new();
            flow.at = Some((DeviceId(id.into()), mode));
            tx.send(flow).unwrap();
        };
        seen("456", UsbMode::Normal);
        seen("123", UsbMode::Install);
        assert_eq!(wait_for_ios(&rx, &id, Some(Duration::from_millis(10))).step().0, "still-away");
        seen("123", UsbMode::Normal);
        assert_eq!(wait_for_ios(&rx, &id, None).step().0, "back-in-ios");
    }

    #[test]
    fn only_a_network_failure_is_called_a_download_problem() {
        use orchard_flow::assets::{Asset, AssetState};
        let failed = |cause| {
            let mut flow = Flow::new();
            flow.assets.set(Asset::RootImage, AssetState::Failed(cause, "why".into()));
            failed_asset(&flow).unwrap()
        };
        assert!(failed_asset(&Flow::new()).is_none());
        let (said, why, exit, code) = failed(orchard_flow::Cause::Network);
        assert!(said.starts_with("A download didn't work. ") && said.contains("internet connection"), "{said}");
        assert_eq!((why.as_str(), exit as u8, code), ("RootImage: why", 7, "download"));
        for cause in [orchard_flow::Cause::Data, orchard_flow::Cause::Other] {
            let (said, _, exit, code) = failed(cause);
            assert!(!said.contains("internet") && !said.contains("download"), "{said}");
            assert_eq!((exit as u8, code), (6, "prepare"));
        }
    }

    /// The flags become the window's Options; none of them leaves the
    /// environment's switches in charge.
    #[test]
    fn the_flags_are_the_windows_options() {
        let tool = |palera1n_version: Option<&str>, port_reset| ToolFlags { palera1n_version: palera1n_version.map(str::to_owned), port_reset };
        assert!(flow_options(None, None, &tool(None, None), None, true, true).unwrap().is_none());
        let o = flow_options(None, None, &tool(None, None), None, false, false).unwrap().unwrap();
        assert!(!o.kloader, "--no-kloader");
        let o = flow_options(Some("dopamine"), None, &tool(Some("2.4"), Some(0)), None, false, true).unwrap().unwrap();
        assert!(o.kloader);
        assert_eq!((o.helper, o.palera1n, o.port_reset), (Some(orchard_flow::Helper::Dopamine), orchard_flow::Palera1n::Two, None));
        let o = flow_options(Some("checkra1n"), None, &tool(Some("3"), Some(15)), None, true, true).unwrap().unwrap();
        assert_eq!((o.helper, o.palera1n, o.port_reset, o.busy_cpu), (Some(orchard_flow::Helper::Checkra1n), orchard_flow::Palera1n::Three, Some(15), true));
        // --palera1n alone: the flow starts by it too, not by the board's
        // default route (ibss on the iPad 5 and the iPhone 7).
        let o = flow_options(None, Some("palera1n"), &tool(None, None), None, false, true).unwrap().unwrap();
        assert_eq!(o.start, Some(orchard_flow::Start::Palera1n));
        // --orchard alone is an option of the run, and reads every form.
        let dev = orchard_flow::Orchard::Dev;
        assert_eq!(flow_options(None, None, &tool(None, None), Some(&dev), false, true).unwrap().unwrap().orchard, dev);
        assert_eq!(parse_orchard("latest"), Ok(orchard_flow::Orchard::Latest));
        assert_eq!(parse_orchard("0.3.25"), Ok(orchard_flow::Orchard::Version("v0.3.25".into())));
        assert!(parse_orchard("nightly").is_err());
        assert_eq!(ios_answer("14.8"), Some(orchard_flow::OsVersion::Below15));
        assert_eq!(ios_answer("15"), Some(orchard_flow::OsVersion::AtLeast15));
        assert_eq!(ios_answer("new"), None);
    }

    /// A route `--access` takes always runs as itself: every name has its
    /// own helper, and one without is refused, never run as palera1n.
    #[test]
    fn every_access_route_runs_as_itself() {
        let tool = ToolFlags { palera1n_version: None, port_reset: None };
        let mut helpers = Vec::new();
        for route in ACCESS_ROUTES {
            let helper = access_helper(route).unwrap_or_else(|| panic!("--access {route} has no helper"));
            assert!(!helpers.contains(&helper), "--access {route} runs as another route");
            helpers.push(helper);
            assert_eq!(flow_options(Some(route), None, &tool, None, false, true).unwrap().unwrap().helper, Some(helper));
        }
        let refused = flow_options(Some("unknown"), None, &tool, None, false, true).unwrap_err();
        assert!(refused.contains("does not run the unknown access route"), "{refused}");
        use clap::Parser;
        assert!(crate::args::Cli::try_parse_from(["orchard", "install", "--access", "unknown"]).is_err());
    }

    /// `install --access amethyst` takes the Amethyst helper app, and its
    /// steps on the device are Amethyst's: no Developer Mode, one restart.
    #[test]
    fn install_takes_the_amethyst_route() {
        use clap::Parser;
        let parsed = crate::args::Cli::try_parse_from(["orchard", "install", "--access", "amethyst"]).map(|cli| cli.command);
        let Ok(crate::args::Command::Install(args)) = parsed else { panic!("--access amethyst does not parse") };
        assert_eq!(args.access.as_deref(), Some("amethyst"));
        let tool = ToolFlags { palera1n_version: None, port_reset: None };
        assert_eq!(flow_options(Some("amethyst"), None, &tool, None, false, true).unwrap().unwrap().helper, Some(orchard_flow::Helper::Amethyst));
        let (steps, note) = helper_steps(Some(orchard_flow::Helper::Amethyst));
        assert!(!steps.iter().any(|s| s.contains("Developer Mode")));
        assert_eq!(note, "Your iPad restarts once. Open Orchard Installer again when it's back.");
        assert!(helper_steps(Some(orchard_flow::Helper::Dopamine)).0[0].contains("Developer Mode"));
    }

    #[test]
    fn launch_can_end_instead_of_waiting_for_pwned_dfu_mode() {
        use clap::Parser;
        let launch = |given: &[&str]| match crate::args::Cli::try_parse_from([&["orchard", "launch"], given].concat()).map(|cli| cli.command) {
            Ok(crate::args::Command::Launch(args)) => args.no_wait,
            _ => panic!("{given:?} does not parse"),
        };
        assert!(launch(&["--no-wait"]));
        assert!(!launch(&[]));
        assert_eq!(Exit::NeedsInput as u8, orchard_cache::Code::NeedsInput.exit_status());
    }

    #[test]
    fn state_names_are_kebab_case() {
        assert_eq!(state_name(&State::start()), "connect");
        assert_eq!(state_name(&State::UsbAccessNeeded), "usb-access-needed");
    }

    #[test]
    fn an_install_that_still_downloads_says_so() {
        use orchard_flow::assets::{Asset, AssetState};
        let device = run(Sequence::HomePower, Phase::ready()).device;
        let installing = |percent, streamed| State::Installing { device: device.clone(), percent, link: Link::Up, streamed, step: None };
        let layout = Layout { total_gb: 128, ipados_gb: 58, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
        let account = |env| State::CreateAccount { device: device.clone(), account: Default::default(), env, erase_approved: false, slow: false };
        let mut flow = Flow::new();
        for asset in [Asset::Palera1n, Asset::Chain, Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::KernelPackage] {
            flow.assets.set(asset, AssetState::Ready);
        }
        let said = Some((Asset::RootImage.downloading(), Asset::RootImage));
        // Everything is there: nothing to say.
        flow.state = account(Some(layout.clone()));
        assert_eq!(download_said(&flow), None);
        flow.assets.set(Asset::RootImage, AssetState::Fetching);
        assert_eq!(download_said(&flow), said);
        // The device not ready yet: that is said, not the download.
        flow.state = account(None);
        assert_eq!(download_said(&flow), None);
        // An install that began: only before the first byte is written.
        flow.state = installing(0, false);
        assert_eq!(download_said(&flow), said);
        flow.state = installing(3, false);
        assert_eq!(download_said(&flow), None);
        flow.state = installing(0, true);
        assert_eq!(download_said(&flow), None);
        flow.state = State::start();
        assert_eq!(download_said(&flow), None);
    }

    #[test]
    fn dfu_steps_follow_the_buttons() {
        assert_eq!(steps(Sequence::HomePower).len(), 4);
        assert!(steps(Sequence::VolumeSequence).iter().any(|(p, _)| plain(p).contains("Volume Up")));
    }

    #[test]
    fn dfu_enter_from_linux_shows_the_full_button_steps() {
        use orchard_flow::rules::{found, Next, Options as FlowOptions};
        use orchard_flow::{Device, DeviceId, Model, OsVersion, Routes, Support};
        let device = Device {
            id: DeviceId("1".into()),
            board: "j71b".into(),
            name: "iPad 6".into(),
            model: Model::IpadHome,
            sequence: Sequence::HomePower,
            support: Support::Supported,
            os: OsVersion::Unknown,
            routes: Routes::default(),
            arm: false,
            a11: false,
            passcode: None,
            whole_device: false,
        };
        let options = FlowOptions { stop_in_dfu: true, ..Default::default() };
        // The install system: Orchard doesn't restart it, the buttons do.
        let view = found(App::Launcher, &options, &device, UsbMode::Install, false);
        assert_eq!(view.next, Next::LinuxSteps);
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        assert!(found_stop(&mut out, &device, UsbMode::Install, &view, 30).is_none());
        let shown = screen.take();
        assert!(shown.contains("DFU mode"), "{shown:?}");
        assert!(shown.contains("Hold Home and Power together"), "{shown:?}");
        assert!(!shown.contains("shut down Linux"), "{shown:?}");
    }

    #[test]
    fn a11_passcode_blocks_palera1n_in_cli_with_ios16_and_dopamine_guidance() {
        use orchard_flow::rules::{found, Next, Options as FlowOptions};
        use orchard_flow::{Access, Device, DeviceId, Helper, Model, OsVersion, Routes, Start, Support, Version};
        let v = |s: &str| Version::parse(s).unwrap();
        let device = Device {
            id: DeviceId("1".into()),
            board: "d221".into(),
            name: "iPhone X".into(),
            model: Model::IphoneNoHome,
            sequence: Sequence::VolumeSequence,
            support: Support::Supported,
            os: OsVersion::Exact(v("16.7.10")),
            routes: Routes {
                access: vec![
                    Access { named: false, helper: Helper::Palera1n, versions: vec![(v("15.0"), None)] },
                    Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1")))] },
                ],
                boot: vec![Start::Ibss, Start::Palera1n],
                kdfu: false,
            },
            arm: false,
            a11: true,
            passcode: Some(true),
            whole_device: false,
        };
        let options = FlowOptions { helper: Some(Helper::Palera1n), ..Default::default() };
        let view = found(App::Installer, &options, &device, UsbMode::Normal, false);
        assert_eq!(view.next, Next::PasscodeBlocksPalera1n);
        assert!(!view.can_continue);
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let stopped = found_stop(&mut out, &device, UsbMode::Normal, &view, 30);
        assert!(matches!(stopped, Some((Exit::NeedsInput, "passcode", _))));
        let shown = screen.take();
        assert!(shown.contains("Face ID / Touch ID & Passcode"), "{shown:?}");
        assert!(shown.contains("since the last restore"), "{shown:?}");
        assert!(shown.contains("--dopamine"), "{shown:?}");
    }

    #[test]
    fn a_dfu_enter_wait_from_linux_ends_with_no_device_in_dfu_mode() {
        let screen = Screen::default();
        let mut out = Out { term: Term::to(Box::new(screen.clone())), json: false };
        let mut waiting = Waiting {
            since: Instant::now() - Duration::from_secs(31),
            shown: true,
            sequence: Some(Sequence::HomePower),
            seen: None,
            dfu: true,
        };
        assert!(idle(&mut out, "found", &mut waiting, 30, None, None).is_some());
        let shown = screen.take();
        assert!(shown.contains("No device showed up in DFU mode in time"), "{shown:?}");
    }

    fn run(sequence: Sequence, phase: Phase) -> Run {
        let device = orchard_flow::Device {
            id: orchard_flow::DeviceId("1".into()),
            board: "j71b".into(),
            name: "iPad 6".into(),
            model: orchard_flow::Model::IpadHome,
            sequence,
            support: orchard_flow::Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: orchard_flow::Routes::default(),
            arm: false,
            a11: false,
            passcode: None,
            whole_device: false,
        };
        Run { device, phase }
    }

    fn rows(run: &Run, seconds: f32) -> Vec<String> {
        recovery_block(run, seconds, None).iter().map(|l| plain(l)).collect()
    }

    #[test]
    fn the_guided_run_lists_its_five_steps() {
        let said = rows(&run(Sequence::HomePower, Phase::ready()), 0.);
        assert_eq!(said[0], "  1  Press Enter to start");
        assert_eq!(said[1].trim_end(), format!("  2  Get ready{} 3 s", " ".repeat(39)));
        assert!(said[2].starts_with("  3  Hold Home and Power ") && said[2].ends_with(" 4 s"), "{}", said[2]);
        assert!(said[3].starts_with("  4  Let go of Power, keep holding Home ") && said[3].ends_with("12 s"), "{}", said[3]);
        assert_eq!(said[4], "  5  Let go when this changes");
        assert_eq!(said[6], "  Having trouble? Press t for tips");
        // The durations end in one column.
        let ends: Vec<usize> = said[1..4].iter().map(|l| l.chars().count()).collect();
        assert_eq!(ends, [ends[0]; 3]);
        // No Home button to hold: Volume Down.
        let said = rows(&run(Sequence::VolumeSequence, Phase::ready()), 0.);
        assert!(said[2].starts_with("  3  Hold Volume Down and Power "));
        assert!(said[3].starts_with("  4  Let go of Power, keep holding Volume Down "));
    }

    #[test]
    fn the_lit_step_counts_down() {
        let lit = |phase: Phase, seconds: f32| {
            let run = run(Sequence::HomePower, phase);
            let block = recovery_block(&run, seconds, None);
            let at = block.iter().position(|l| l.first().is_some_and(|(_, color)| *color == BLUE)).unwrap();
            (at, plain(&block[at]))
        };
        let (at, said) = lit(Phase::GetReady, 0.2);
        assert!(at == 1 && said.contains(" 3 s  "), "{said}");
        // Step 3 is one countdown of 4 s over the hold and the restart.
        let (at, said) = lit(Phase::Hold, 0.5);
        assert!(at == 2 && said.contains(" 4 s  "), "{said}");
        let (at, said) = lit(Phase::Restarted, 0.5);
        assert!(at == 2 && said.contains(" 2 s  "), "{said}");
        let (at, said) = lit(Phase::LetGo, 11.5);
        assert!(at == 3 && said.contains(" 1 s  "), "{said}");
        // The bar is as wide whatever it shows.
        let width = |said: &str| said.chars().filter(|c| matches!(c, '█' | '░')).count();
        assert_eq!((width(&lit(Phase::GetReady, 0.).1), width(&lit(Phase::GetReady, 3.).1)), (COUNT_BAR, COUNT_BAR));
        assert_eq!(countdown(&run(Sequence::HomePower, Phase::LetGo), 30.), Some((0, 1.)));
        assert_eq!(countdown(&run(Sequence::HomePower, Phase::Waiting), 1.), None);
        // Stop only until the restart went out.
        for (phase, stop) in [(Phase::GetReady, true), (Phase::Hold, true), (Phase::Restarted, false), (Phase::LetGo, false), (Phase::Waiting, false)] {
            let said = rows(&run(Sequence::HomePower, phase.clone()), 0.);
            assert_eq!(said.last().unwrap() == "  Esc Stop", stop, "{phase:?}");
        }
    }

    #[test]
    fn the_apple_tvs_guided_runs_are_their_own() {
        // The Apple TV HD: Menu and Play/Pause held 2 s, then about 8 s more.
        let said = rows(&run(Sequence::MenuPlayPause, Phase::ready()), 0.);
        assert!(said[2].starts_with("  3  Hold Menu and Play/Pause ") && said[2].ends_with(" 2 s"), "{}", said[2]);
        assert!(said[3].starts_with("  4  Keep holding Menu and Play/Pause ") && said[3].ends_with("~8 s"), "{}", said[3]);
        assert_eq!(said[4], "  5  Let go when this changes");
        let hold = rows(&run(Sequence::MenuPlayPause, Phase::Hold), 0.5);
        assert!(hold[2].contains(" 2 s  "), "{}", hold[2]);
        assert_eq!(hold.last().unwrap(), "  Esc Stop");
        let keep = rows(&run(Sequence::MenuPlayPause, Phase::LetGo), 0.5);
        assert!(keep[3].contains(" 8 s  "), "{}", keep[3]);
        // The Apple TV 4K: three steps, no countdown, no Stop.
        let said = rows(&run(Sequence::Cable, Phase::ready()), 0.);
        assert_eq!(&said[..3], ["  1  Press Enter to start", "  2  Press the button on your cable, if it has one", "  3  Wait until this changes"]);
        let restarting = rows(&run(Sequence::Cable, Phase::Hold), 0.5);
        assert_eq!(restarting.last().unwrap(), "");
        // By hand, where tvOS can't be reached: the power cord.
        let steps: Vec<String> = steps(Sequence::Cable).iter().map(|(p, _)| plain(p)).collect();
        assert_eq!(steps, ["Unplug the power cord", "Plug the power cord back in", "Wait until this changes"]);
    }

    #[test]
    fn the_guided_run_says_what_went_wrong() {
        // The words are an iPad's once the device is known to be one.
        orchard_flow::set_device_model_here(orchard_flow::Model::IpadHome);
        let first = |phase: Phase| {
            let block = recovery_block(&run(Sequence::HomePower, phase), 0., None);
            (plain(&block[0]), block[0][1].1)
        };
        assert_eq!(first(Phase::Waiting), ("  That didn't work. Let go of all buttons. Your iPad is restarting, which can take up to a minute.".into(), YELLOW));
        assert_eq!(
            first(Phase::Ready { again: true, problem: None }),
            ("  That didn't work. Your iPad is in recovery mode again. Start holding as soon as step 3 lights up.".into(), YELLOW)
        );
        // Why the installer couldn't reach it, muted, and before "again".
        assert_eq!(first(Phase::Ready { again: true, problem: Some("the device did not answer".into()) }), ("  The device did not answer".into(), MUTED));
        assert_eq!(recovery_note(&run(Sequence::HomePower, Phase::ready())), None);
        assert_eq!(recovery_note(&run(Sequence::HomePower, Phase::Hold)), None);
    }

    #[test]
    fn enter_starts_the_guided_run_and_esc_stops_it() {
        let keys = |phase: Phase, typed: &str| recovery_events(&phase, &typed.chars().collect::<Vec<_>>());
        assert_eq!(keys(Phase::ready(), "\n"), [Event::Continue]);
        assert_eq!(keys(Phase::Ready { again: true, problem: None }, "\r"), [Event::Continue]);
        // Once: a second Enter in the same moment starts nothing more.
        assert_eq!(keys(Phase::ready(), "\n\n"), [Event::Continue]);
        assert_eq!(keys(Phase::ready(), "q\x1bt"), []);
        for phase in [Phase::GetReady, Phase::Hold] {
            assert_eq!(keys(phase.clone(), "\x1b"), [Event::Cancel]);
            assert_eq!(keys(phase.clone(), "q"), [Event::Cancel]);
            assert_eq!(keys(phase, "\n"), []);
        }
        // An arrow key is not Esc, and the restart can't be taken back.
        assert_eq!(keys(Phase::Hold, "\x1b[C\x1bOD"), []);
        for phase in [Phase::Restarted, Phase::LetGo, Phase::Waiting] {
            assert_eq!(keys(phase, "\x1bq\n"), []);
        }
        // Started and stopped in one go.
        assert_eq!(keys(Phase::ready(), "\nq"), [Event::Continue, Event::Cancel]);
    }

    #[test]
    fn the_guided_run_has_a_name_for_each_phase() {
        let names: Vec<_> = [Phase::ready(), Phase::GetReady, Phase::Hold, Phase::Restarted, Phase::LetGo, Phase::Waiting].iter().map(phase_name).collect();
        assert_eq!(names, ["ready", "get-ready", "hold", "restarted", "let-go", "waiting"]);
    }


    /// The widths the terminal's output is checked at: 80, 60 and 40
    /// columns (a row may take one less: the last column stays free), and
    /// no known width.
    const ROOMS: [Option<usize>; 4] = [Some(79), Some(59), Some(39), None];

    /// LINES as the terminal gets them in ROOM columns, each checked: no
    /// row wider than ROOM.
    fn shown(lines: &[Vec<Span>], room: Option<usize>) -> Vec<String> {
        let rows: Vec<String> = lines.iter().flat_map(|line| super::super::term::fit_line(line, room)).map(|row| plain(&row)).collect();
        if let Some(room) = room {
            for row in &rows {
                assert!(text_width(row) <= room, "{room}: {row:?} is {} wide", text_width(row));
            }
        }
        rows
    }

    /// The storage of the run of 2026-12-16: 64 GB of iPadOS and an
    /// earlier Debian after it.
    fn split_layout() -> Layout {
        // The words depend on the device kind, which other tests set too.
        orchard_flow::set_device_model_here(orchard_flow::Model::IpadHome);
        let part = |name: &str, filesystem: &str, gb| orchard_flow::Partition { name: name.into(), filesystem: filesystem.into(), gb };
        Layout { total_gb: 128, ipados_gb: 64, ipados_used_gb: 54, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![part("boot", "Not inspected", 1), part("debian", "Not inspected", 63)], goes: None, outside_bytes: 0, stays: vec![] }
    }

    /// The long lines of that run, which the terminal broke mid-word
    /// ("…from sta/rting it.", "…iPadOS and Debi/an."): wrapped at a space
    /// under their indent at every width, and as they were without one.
    #[test]
    fn long_lines_wrap_at_words_under_their_indent() {
        let said = [
            "  Quit it if starting your iPad doesn't work: it can keep the installer from starting it.",
            "  The installer then starts your iPad to split the storage between iPadOS and Debian.",
            "  Plug your iPad or iPhone into this computer with a USB cable. Then unlock it and tap Trust.",
            "  It may freeze or look idle for a long time. That doesn't mean it's finished or failed.",
        ];
        for text in said {
            for room in ROOMS {
                let rows = shown(&[vec![s(text, SUB)]], room);
                // Nothing lost, no word broken: the words are the same.
                assert_eq!(rows.join(" ").split_whitespace().collect::<Vec<_>>(), text.split_whitespace().collect::<Vec<_>>(), "{room:?}");
                match room {
                    None => assert_eq!(rows, [text]),
                    Some(_) => {
                        assert!(rows.len() > 1, "{room:?}: {rows:?}");
                        for row in &rows {
                            assert!(row.starts_with("  ") && !row.starts_with("   ") && !row.ends_with(' '), "{room:?}: {row:?}");
                        }
                    }
                }
            }
        }
        assert_eq!(
            shown(&[vec![s(said[0], SUB)]], Some(79)),
            ["  Quit it if starting your iPad doesn't work: it can keep the installer from", "  starting it."]
        );
        // A notice: its next rows start under its words, after the mark.
        let notice = vec![s("! ", YELLOW), s("The storage is being resized. Ctrl-C again within 5 seconds quits; the resize goes on on your iPad either way.", YELLOW)];
        let rows = shown(&[notice], Some(59));
        assert!(rows[0].starts_with("! The storage") && rows[1..].iter().all(|row| row.starts_with("  ") && !row.starts_with("   ")), "{rows:?}");
        // A numbered step: under its words, after the number.
        let step = vec![s("  2  ", MUTED), s("Tap Trust on your iPad, then open Settings and allow the developer there", FG)];
        let rows = shown(&[step], Some(39));
        assert!(rows[1..].iter().all(|row| row.starts_with("     ") && !row.starts_with("      ")), "{rows:?}");
    }

    #[test]
    fn the_install_tools_line_names_the_build_not_its_url() {
        let url = "https://github.com/OrchardLinux/orchard/releases/download/dev-20261216.0416";
        assert_eq!(published_said(url), "Orchard dev-20261216.0416");
        assert_eq!(published_said("https://github.com/OrchardLinux/orchard/releases/download/v0.9.0"), "Orchard v0.9.0");
        // Somewhere else: as it is, broken after a `/` where it must be.
        let other = "https://example.org/a/place/of/its/own/with/a/long/path/to/the/install/tools/of/a/build";
        assert_eq!(published_said(other), other);
        for room in ROOMS {
            let line = |from: &str| vec![s(format!("  Install tools published with {}", published_said(from)), MUTED)];
            match room {
                Some(39) => assert_eq!(shown(&[line(url)], room), ["  Install tools published with Orchard", "  dev-20261216.0416"]),
                _ => assert_eq!(shown(&[line(url)], room), ["  Install tools published with Orchard dev-20261216.0416"]),
            }
            let rows = shown(&[line(other)], room);
            assert_eq!(rows.concat().replace(' ', ""), format!("Installtoolspublishedwith{other}"), "{room:?}");
            assert!(rows.iter().all(|row| row.starts_with("  ")), "{rows:?}");
            assert!(room.is_none() || rows[..rows.len() - 1].iter().all(|row| row.ends_with('/') || row.ends_with("with")), "{rows:?}");
        }
    }

    /// "  Now    [bar]  iPadOS 64 GB, 54 GB used · boot" / " 1 GB · debian
    /// 63 GB": the bars get shorter, then the legends go under them; the
    /// Now and After bars start and end in the same columns either way.
    #[test]
    fn the_storage_bars_fit_the_terminal_and_stay_aligned() {
        let layout = split_layout();
        let cells = |row: &str| row.chars().filter(|c| matches!(c, '▓' | '░' | '▒' | '█')).count();
        let bar_at = |row: &str| row.chars().position(|c| matches!(c, '▓' | '░' | '▒' | '█'));
        for room in ROOMS {
            let now = shown(&now_rows(&layout, "Debian", room), room);
            // The After row as the overview prints it, and again for a size typed.
            for gb in [63, 9] {
                let after = shown(&after_rows(&layout, gb, "Debian", room), room);
                assert!(now[0].starts_with("  Now    ") && after[0].starts_with("  After  "), "{room:?}");
                assert_eq!((bar_at(&now[0]), bar_at(&after[0])), (Some(LAYOUT_LABEL), Some(LAYOUT_LABEL)), "{room:?}");
                assert_eq!(cells(&now[0]), cells(&after[0]), "{room:?}: {now:?} {after:?}");
                assert!(cells(&now[0]) >= LAYOUT_BAR_MIN && cells(&now[0]) <= LAYOUT_BAR, "{room:?}: {now:?}");
                // Beside the bars or under them, the same for both.
                assert_eq!(now.len() > 1, after.len() > 1, "{room:?}: {now:?} {after:?}");
                for below in now[1..].iter().chain(&after[1..]) {
                    assert!(below.starts_with(&" ".repeat(LAYOUT_LABEL)) && cells(below) == 0, "{room:?}: {below:?}");
                }
                assert!(after.concat().contains(&format!("iPadOS {} GB · Debian {gb} GB", 128 - gb)), "{after:?}");
            }
            // The legend whole, in its words.
            let legend: Vec<&str> = "iPadOS 64 GB, 54 GB used · boot 1 GB · debian 63 GB".split(' ').collect();
            let words: Vec<String> = now.iter().flat_map(|row| row.split_whitespace()).map(str::to_owned).collect();
            assert!(words.ends_with(&legend.iter().map(|w| w.to_string()).collect::<Vec<_>>()), "{room:?}: {now:?}");
        }
        // No width: as designed, 40 cells and the legend beside them.
        assert_eq!(shown(&now_rows(&layout, "Debian", None), None), [format!("  Now    {}{}{}  iPadOS 64 GB, 54 GB used · boot 1 GB · debian 63 GB", "▓".repeat(17), "░".repeat(3), "▒".repeat(20))]);
        assert_eq!(shown(&after_rows(&layout, 63, "Debian", None), None).len(), 1);
        // 80 columns: shorter bars, the legends still beside them.
        let (wide, below) = storage_fit(&layout, "Debian", Some(79));
        assert_eq!((wide, below), (17, false));
        // 60 and 40: the legends under the bars, which have the row.
        assert_eq!(storage_fit(&layout, "Debian", Some(59)), (40, true));
        assert_eq!(storage_fit(&layout, "Debian", Some(39)), (30, true));
        assert_eq!(
            shown(&after_rows(&layout, 63, "Debian", Some(39)), Some(39)),
            [format!("  After  {}{}{}", "▓".repeat(13), "░".repeat(2), "█".repeat(15)), "         iPadOS 65 GB · Debian 63 GB".to_owned()]
        );
    }

    /// "  × boot            Not inspected1 GB": the columns come from what
    /// is in them, and the engine's placeholder is never shown.
    #[test]
    fn the_erase_list_sizes_its_columns_and_never_says_not_inspected() {
        let rows = |parts: &[(&str, &str, u32)]| -> Vec<String> { partition_rows(parts).iter().map(|row| plain(row)).collect() };
        // That run's list: nothing known of either partition.
        assert_eq!(rows(&[("boot", "Not inspected", 1), ("debian", "Not inspected", 63)]), ["  ✕ boot            1 GB", "  ✕ debian          63 GB"]);
        for placeholder in ["Not inspected", "not inspected", "NOT INSPECTED", " Not Inspected "] {
            assert_eq!(shown_filesystem(placeholder), "");
            assert!(!rows(&[("boot", placeholder, 1), ("root", "ext4", 63)]).concat().to_lowercase().contains("inspected"));
        }
        // Known and unknown side by side: the sizes in one column.
        assert_eq!(rows(&[("boot", "Not inspected", 1), ("root", "ext4", 63)]), ["  ✕ boot                        1 GB", "  ✕ root            ext4        63 GB"]);
        // A value as long as its column, or longer: the column grows, and
        // two spaces stay before the next.
        let long = rows(&[("a-partition-with-a-long-name", "thirteen-char", 1), ("boot", "vfat", 2)]);
        assert_eq!(long, ["  ✕ a-partition-with-a-long-name  thirteen-char  1 GB", "  ✕ boot                          vfat           2 GB"]);
        // The whole iPad's list: iPadOS first.
        assert_eq!(rows(&[("iPadOS", "apfs", 64), ("boot", "Not inspected", 1)]), ["  ✕ iPadOS          apfs        64 GB", "  ✕ boot                        1 GB"]);
        // On the terminal, both lists of that run.
        let layout = split_layout();
        for columns in [None, Some(80), Some(40)] {
            let screen = Screen::default();
            let mut out = Out { term: Term::wide(Box::new(screen.clone()), columns), json: false };
            assert!(erase_consent(&mut out, &layout.outside.iter().collect::<Vec<_>>(), true, "Before splitting", "The partitions after iPadOS are erased, and Debian gets their space."));
            let said = screen.take();
            assert!(said.contains("  ✕ boot            1 GB\n  ✕ debian          63 GB\n"), "{said:?}");
            assert!(!said.to_lowercase().contains("inspected"), "{said:?}");
        }
    }

    /// "! Brave Browser is using your iPad", four times in one step: the
    /// flow forgets the program each time the device leaves USB on its way
    /// into DFU mode. Once per program; again only when the device was
    /// there without it for a while.
    #[test]
    fn a_program_using_the_device_is_said_once() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut notice = UsedNotice::default();
        assert!(notice.say(Some("Brave Browser"), true, at(0)));
        assert!(!notice.say(Some("Brave Browser"), true, at(1)));
        // Into recovery mode, DFU mode and back: off USB, there again, and
        // the program found again a moment later, each time.
        for round in 0..4 {
            let t = 10 + round * 40;
            assert!(!notice.say(None, true, at(t)));
            assert!(!notice.say(None, false, at(t + 1)));
            assert!(!notice.say(None, false, at(t + 30)));
            assert!(!notice.say(None, true, at(t + 31)));
            assert!(!notice.say(Some("Brave Browser"), true, at(t + 33)), "round {round}");
        }
        // Another program is another notice.
        assert!(notice.say(Some("Google Chrome"), true, at(200)));
        assert!(notice.say(Some("Brave Browser"), true, at(201)));
        assert!(!notice.say(Some("Brave Browser"), true, at(202)));
        // It let go while the device stayed, and has it again later.
        assert!(!notice.say(None, true, at(210)));
        assert!(!notice.say(None, true, at(215)));
        assert!(notice.say(Some("Brave Browser"), true, at(210 + USED_AGAIN.as_secs())));
    }

    /// The same through the run's loop: flows as the driver sends them.
    #[test]
    fn the_using_notice_stands_once_on_the_terminal() {
        let screen = Screen::default();
        let mut out = Out { term: Term::wide(Box::new(screen.clone()), Some(80)), json: false };
        let cli = <crate::args::Cli as clap::Parser>::try_parse_from(["orchard", "install", "omarchy-a"]).unwrap();
        let mut shared = Shared::new(App::Installer, 0, &cli.global);
        let mut flow = Flow::new();
        for _ in 0..4 {
            flow.used_by = Some((4683, "Brave Browser".into()));
            assert!(matches!(shared.see(&mut out, &flow), Next::Go { .. }));
            flow.used_by = None;
            assert!(matches!(shared.see(&mut out, &flow), Next::Go { .. }));
        }
        let said = screen.take();
        assert_eq!(said.matches("Brave Browser is using your").count(), 1, "{said:?}");
        assert_eq!(said.matches("Quit it if starting your").count(), 1, "{said:?}");
        // Its explanation is wrapped under its indent, not by the terminal.
        assert!(said.contains(" from\n  starting it.\n"), "{said:?}");
        flow.used_by = Some((99, "Google Chrome".into()));
        shared.see(&mut out, &flow);
        assert!(screen.take().contains("Google Chrome is using your"));
    }

    fn split_progress(released: u64) -> orchard_flow::SplitProgress {
        let mb = 1_000_000u64;
        orchard_flow::SplitProgress { before_bytes: 64_000 * mb, target_bytes: 62_200 * mb, measured_bytes: 64_000 * mb - released * mb, step_target_bytes: Some(63_000 * mb), confirmed_at: None, started_at: None }
    }

    /// "Shrink iPadOS  [bar]  0%  0 of 1.8 GB released  2:00": drawn again
    /// in place, so it never takes more than its row, at any width.
    #[test]
    fn the_progress_rows_never_wrap() {
        use super::super::term::fit_live;
        let time = || Some(s("  2:00", MUTED));
        let bar_cells = |text: &str| text.chars().filter(|c| matches!(c, '█' | '▒' | '░')).count();
        for released in [0, 900, 1800] {
            let p = split_progress(released);
            // The bar gets shorter, then what is released goes, then the bar.
            let mut last = (SHRINK_BAR, true);
            for columns in [200, 80, 70, 62, 60, 50, 44, 40, 34, 30] {
                // As the live line is drawn: the spinner before it, the time after it.
                let room = columns - 1;
                let line = shrink_line("Shrink iPadOS", &p, Some(room - 2 - 8));
                let text = format!("⠹ {}", plain(&fit_live(line.clone(), time(), Some(room - 2))));
                assert!(text_width(&text) <= room, "{columns}: {text:?}");
                let now = (bar_cells(&text), text.contains("released"));
                assert!(now.0 == 0 || (SHRINK_BAR_MIN..=SHRINK_BAR).contains(&now.0), "{columns}: {text:?}");
                assert!(now.1 <= last.1 && (now.1 != last.1 || now.0 <= last.0), "{columns}: {text:?} after {last:?}");
                last = now;
                if released == 0 {
                    let wanted = match columns {
                        72.. => (SHRINK_BAR, true),
                        70 => (18, true),
                        62 => (SHRINK_BAR_MIN, true),
                        50..=61 => (SHRINK_BAR, false),
                        44 => (14, false),
                        40 => (10, false),
                        _ => (0, false),
                    };
                    assert_eq!(now, wanted, "{columns}: {text:?}");
                }
                // The step, its percent and the time stay to the last.
                assert!(text.starts_with("⠹ Shrink iPadOS  ") && text.contains('%') && text.ends_with("  2:00"), "{columns}: {text:?}");
            }
            assert!(plain(&shrink_line("Shrink iPadOS", &p, None)).ends_with("of 1.8 GB released"));
        }
        assert_eq!(plain(&shrink_line("Shrink iPadOS", &split_progress(0), Some(28))), "Shrink iPadOS  0%");
        assert_eq!(plain(&shrink_line("Shrink iPadOS", &split_progress(0), Some(29))), format!("Shrink iPadOS  {}{}  0%", "▒".repeat(6), "░".repeat(4)));
        // The write: the speed goes after the bar is at its shortest.
        for (columns, said) in [
            (None, format!("{}{}   42%  Writing the system  12.3 MB/s", "█".repeat(13), "░".repeat(19))),
            (Some(80), format!("{}{}   42%  Writing the system  12.3 MB/s", "█".repeat(13), "░".repeat(19))),
            (Some(60), format!("{}{}   42%  Writing the system  12.3 MB/s", "█".repeat(5), "░".repeat(7))),
            (Some(50), format!("{}{}   42%  Writing the system", "█".repeat(5), "░".repeat(8))),
            (Some(40), "42%  Writing the system".to_owned()),
            (Some(30), "42%  Writing the system".to_owned()),
        ] {
            let room = columns.map(|columns: usize| columns - 1 - 2 - 8);
            let line = write_line(42, "Writing the system", Some("12.3 MB/s"), false, room);
            assert_eq!(plain(&line), said, "{columns:?}");
            // Below its words alone the live line cuts them (30 columns).
            let drawn = fit_live(line, time(), columns.map(|columns| columns - 1 - 2));
            assert!(columns.is_none_or(|columns| spans_width(&drawn) <= columns - 1 - 2), "{columns:?}: {drawn:?}");
            assert!(columns == Some(30) || plain(&drawn) == format!("{said}  2:00"), "{columns:?}: {drawn:?}");
        }
        // The step of "Finishing up" is cut, not dropped, while some fits.
        let line = write_line(100, "Finishing up", Some("Setting up the boot partition"), true, Some(49));
        assert_eq!(plain(&line), format!("{}  100%  Finishing up  Setting up the b…", "█".repeat(10)));
        assert!(spans_width(&line) <= 49);
        // Any live line: its note goes first, then its words are cut; the
        // time goes only when nothing else is left to give.
        let live = |room| plain(&fit_live(vec![s("Starting Apple's restore system on your iPad", FG), s("  a few minutes", MUTED)], time(), room));
        assert_eq!(live(None), "Starting Apple's restore system on your iPad  a few minutes  2:00");
        assert_eq!(live(Some(77)), "Starting Apple's restore system on your iPad  a few minutes  2:00");
        assert_eq!(live(Some(57)), "Starting Apple's restore system on your iPad  2:00");
        assert_eq!(live(Some(37)), "Starting Apple's restore syste…  2:00");
        assert_eq!(live(Some(14)), "Starting Appl…");
    }

    /// The DFU steps, the guided run with its countdown and the tabs, at
    /// every width: no row wider than the terminal, and as designed without one.
    #[test]
    fn the_dfu_steps_fit_the_terminal() {
        for room in ROOMS {
            for sequence in [Sequence::HomePower, Sequence::VolumeSequence, Sequence::VolumeDownSide, Sequence::MenuPlayPause, Sequence::Cable] {
                let rows: Vec<Vec<Span>> = steps(sequence).into_iter().enumerate().flat_map(|(i, (parts, duration))| step_rows(s(format!("  {}  ", i + 1), MUTED), parts, if duration.is_empty() { vec![] } else { vec![s(duration, MUTED)] }, 5, room)).collect();
                let said = shown(&rows, room);
                assert!(said.iter().all(|row| row.starts_with("  ")), "{room:?}: {said:?}");
            }
            for (sequence, _) in TABS {
                let tabs = shown(&tab_rows(sequence, room), room);
                assert_eq!(tabs.len(), if room.is_some_and(|room| room < 61) { 3 } else { 1 }, "{room:?}: {tabs:?}");
                assert_eq!(tabs.concat().matches('[').count(), 1);
            }
            for seconds in [0., 4., 9.] {
                for phase in [Phase::ready(), Phase::GetReady, Phase::Hold, Phase::Restarted, Phase::LetGo, Phase::Waiting] {
                    let block = recovery_block(&run(Sequence::HomePower, phase.clone()), seconds, room);
                    let said = shown(&block, room);
                    // The durations and the countdown start in one column.
                    let tail_at = |row: &Vec<Span>| row.iter().position(|(text, _)| text.ends_with(" s") || text.ends_with(" s  "));
                    // (A tail under its words is on a row of its own.)
                    let tails: Vec<usize> = block.iter().filter_map(|row| tail_at(row).filter(|at| *at >= 3).map(|at| spans_width(&row[..at]))).collect();
                    assert!(tails.windows(2).all(|pair| pair[0] == pair[1]), "{room:?}: {tails:?} {said:?}");
                    // The countdown's bar stays whole, on the row of its seconds.
                    for row in said.iter().filter(|row| row.contains('█') || row.contains('░')) {
                        assert_eq!(row.chars().filter(|c| matches!(c, '█' | '░')).count(), COUNT_BAR, "{room:?}: {row:?}");
                        assert!(row.contains(" s  "), "{room:?}: {row:?}");
                    }
                }
            }
        }
        // 80 columns and none: the column where it was designed.
        let row = |room| -> Vec<String> { step_rows(s("  2  ", MUTED), vec![s("Hold Home and Power together", FG)], vec![s("~10 s", MUTED)], 5, room).iter().map(|row| plain(row)).collect() };
        assert_eq!(row(None), [format!("  2  Hold Home and Power together{}~10 s", " ".repeat(20))]);
        assert_eq!(row(Some(79)), row(None));
        // Narrower: the column moves in, on the same row while it fits.
        assert_eq!(row(Some(44)), ["  2  Hold Home and Power together      ~10 s"]);
        assert_eq!(row(Some(40)), ["  2  Hold Home and Power together  ~10 s"]);
        // Then it goes under the words.
        assert_eq!(row(Some(39)), ["  2  Hold Home and Power together", "     ~10 s"]);
    }

    /// "❯ Split the storage      iPadOS gives up space for Debian": the
    /// second column under the first where the row doesn't fit; the mark
    /// stays on the row's first line.
    #[test]
    fn a_choice_of_two_columns_fits_the_terminal() {
        use super::super::term::pick_rows;
        let rows = [
            vec![s(format!("{:<24}", "Split the storage"), FG), s("iPadOS gives up space for Debian", MUTED)],
            vec![s(format!("{:<24}", "Skip this step"), FG), s("only if this iPad has been set up before", MUTED)],
        ];
        for room in ROOMS {
            for (i, row) in rows.iter().enumerate() {
                let marked: Vec<String> = pick_rows(row, true, room).iter().map(|row| plain(row)).collect();
                let plain_rows: Vec<String> = pick_rows(row, false, room).iter().map(|row| plain(row)).collect();
                assert!(marked[0].starts_with("  ❯ ") && plain_rows[0].starts_with("    "), "{room:?}: {marked:?}");
                // The mark only moves: both draw the same rows otherwise.
                assert_eq!(marked.len(), plain_rows.len());
                assert_eq!(marked[0].replacen('❯', " ", 1), plain_rows[0]);
                assert_eq!(marked[1..], plain_rows[1..]);
                assert!(marked[1..].iter().all(|row| row.starts_with("      ") && !row.contains('❯')), "{room:?}: {marked:?}");
                if let Some(room) = room {
                    assert!(marked.iter().all(|row| text_width(row) <= room), "{room}: {marked:?}");
                }
                let one = room.is_none_or(|room| room >= if i == 0 { 60 } else { 68 });
                assert_eq!(marked.len() == 1, one, "{room:?}: {marked:?}");
            }
        }
        let narrow: Vec<String> = pick_rows(&rows[1], true, Some(39)).iter().map(|row| plain(row)).collect();
        assert_eq!(narrow, ["  ❯ Skip this step", "      only if this iPad has been set up", "      before"]);
    }

    /// "  Press y to use the whole iPad instead (iPadOS is erased), or Enter
    /// to split the" / "storage:": its first rows stand above, and what is
    /// typed follows the last, which is indented as the question is.
    #[test]
    fn a_long_question_is_asked_on_rows_of_its_own() {
        let question = "  Press y to use the whole iPad instead (iPadOS is erased), or Enter to split the storage: ";
        for (columns, asked) in [
            (None, question.to_owned()),
            (Some(120), question.to_owned()),
            (Some(82), "  Press y to use the whole iPad instead (iPadOS is erased), or Enter to\n  split the storage: ".to_owned()),
            (Some(60), "  Press y to use the whole iPad instead (iPadOS is\n  erased), or Enter to split the storage: ".to_owned()),
            (Some(40), "  Press y to use the whole iPad\n  instead (iPadOS is erased), or\n  Enter to split the storage: ".to_owned()),
        ] {
            let screen = Screen::default();
            let mut out = Out { term: Term::wide(Box::new(screen.clone()), columns), json: false };
            out.term.open_prompt(vec![s(question, FG)], false);
            assert_eq!(screen.take(), asked, "{columns:?}");
            // A line said meanwhile goes above the row typed into, which is drawn again.
            out.term.prompt_key(b'y');
            screen.take();
            out.warn("Reconnect the cable");
            let last = asked.rsplit('\n').next().unwrap();
            assert_eq!(screen.take(), format!("\r\x1b[2K! Reconnect the cable\n{last}y"), "{columns:?}");
            assert_eq!(out.term.close_prompt(true), "y");
        }
    }

    /// On the ramdisk route no iPadOS runs and nothing is unlocked: its own
    /// lines say Apple's restore system.
    #[test]
    fn the_ramdisk_route_says_what_runs_on_the_device() {
        use orchard_flow::Helper;
        assert_eq!(running_said(Some(Helper::Ramdisk)), "Your iPad runs Apple's restore system with the installer's program");
        assert_eq!(starting_said(Some(Helper::Ramdisk)), ("Starting Apple's restore system on your iPad", "a few minutes"));
        for helper in [None, Some(Helper::Palera1n), Some(Helper::Dopamine)] {
            assert_eq!(running_said(helper), "Your iPad is running iPadOS with the installer's app");
            assert_eq!(starting_said(helper), ("Starting your iPad", "about a minute"));
        }
        for said in [running_said(Some(Helper::Ramdisk)), starting_said(Some(Helper::Ramdisk)).0] {
            assert!(!said.contains("iPadOS") && !said.contains("iOS") && !said.to_lowercase().contains("unlock"), "{said}");
        }
    }

    /// While the ramdisk route resizes, the first Ctrl-C only says so; a
    /// second one within RESIZE_QUIT quits, and after it the first is forgotten.
    #[test]
    fn the_first_ctrl_c_never_quits_a_ramdisk_resize() {
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        assert_eq!(resize_interrupt(0, None, at(0)), ResizeInterrupt::Wait);
        assert_eq!(resize_interrupt(1, None, at(0)), ResizeInterrupt::Warn);
        assert_eq!(resize_interrupt(1, Some(at(0)), at(100)), ResizeInterrupt::Wait);
        assert_eq!(resize_interrupt(1, Some(at(0)), at(4900)), ResizeInterrupt::Wait);
        assert_eq!(resize_interrupt(2, Some(at(0)), at(4900)), ResizeInterrupt::Quit);
        assert_eq!(resize_interrupt(1, Some(at(0)), at(5000)), ResizeInterrupt::Forget);
        // Forgotten: the next press is a first one again.
        assert_eq!(resize_interrupt(1, None, at(9000)), ResizeInterrupt::Warn);
    }

    /// What the run prints through its own helpers, at each width: nothing
    /// wider than the terminal, and without a width as it always was.
    #[test]
    fn what_the_run_says_fits_the_terminal() {
        let say = |out: &mut Out| {
            split_overview(out, &split_layout(), 63, "Debian", None);
            out.warn("Brave Browser is using your iPad");
            out.sub("Quit it if starting your iPad doesn't work: it can keep the installer from starting it.");
            out.para("Nothing was lost. Once the installer's app runs again, the split continues at 63 GB for Debian, as you approved.");
            out.muted(format!("Install tools published with {}", published_said("https://github.com/OrchardLinux/orchard/releases/download/dev-20261216.0416")));
            out.ok_note("The storage is split", "iPadOS 65 GB · Debian 63 GB");
            out.fail("Debian needs at least 8 GB, and iPadOS can spare 3 GB right now");
            out.term.live_restart(vec![s("Starting Apple's restore system on your iPad", FG), s("  a few minutes", MUTED)]);
            out.term.live(None);
        };
        let said = |columns: Option<usize>| {
            let screen = Screen::default();
            let mut out = Out { term: Term::wide(Box::new(screen.clone()), columns), json: false };
            say(&mut out);
            screen.take().replace("\r\x1b[2K", "\n").replace("\x1b[K", "").replace('\r', "\n")
        };
        for columns in [80, 60, 40] {
            let text = said(Some(columns));
            for line in text.lines() {
                assert!(text_width(line) < columns, "{columns}: {line:?}");
            }
            assert!(text.contains("\n! Brave Browser is using your iPad\n"), "{columns}: {text:?}");
        }
        // Without a width nothing is wrapped: each thing said is one line,
        // the paragraph at its 76 columns.
        let plain = said(None);
        assert!(plain.contains("  Quit it if starting your iPad doesn't work: it can keep the installer from starting it.\n"), "{plain:?}");
        assert!(plain.contains(&format!("  Now    {}{}{}  iPadOS 64 GB, 54 GB used · boot 1 GB · debian 63 GB\n", "▓".repeat(17), "░".repeat(3), "▒".repeat(20))), "{plain:?}");
        assert!(plain.contains("  Nothing was lost. Once the installer's app runs again, the split continues\n  at 63 GB for Debian, as you approved.\n"), "{plain:?}");
        assert!(plain.contains("⠋ Starting Apple's restore system on your iPad  a few minutes"), "{plain:?}");
    }

    #[test]
    fn the_layout_bars_fill_their_width() {
        let layout = Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
        let width = |row: Vec<Span>| row.iter().map(|(t, _)| t.chars().count()).sum::<usize>();
        assert_eq!(width(layout_bar(&layout, 128, None, 40)), 40);
        assert_eq!(width(layout_bar(&layout, 58, Some(70), 40)), 40);
    }

    fn on_port(mode: orchard_usb::Mode, location: &str, product: &str, ecid: Option<&str>, system: Option<orchard_usb::System>) -> orchard_usb::Device {
        orchard_usb::Device {
            mode,
            system,
            location: location.into(),
            product: Some(product.into()),
            identity: orchard_usb::Identity { ecid: ecid.map(str::to_owned), ..Default::default() },
            approval_pending: false,
            address: 0,
        }
    }

    #[test]
    fn a_launch_that_names_no_device_counts_every_state_before_it_touches_one() {
        use orchard_usb::{Mode, System};
        let phone = on_port(Mode::Normal, "0x1100000", "iPhone", None, None);
        // The matrix's three: a phone in iOS, a phone in DFU mode, an iPad
        // running its installed system. None is taken: the run can't know.
        let dfu = on_port(Mode::Dfu, "0x2100000", "Apple Mobile Device (DFU Mode)", Some("000012345678ABCD"), None);
        let ipad = on_port(Mode::Linux, "0x3100000", "Omarchy", None, Some(System::Installed));
        match on_usb(&[phone.clone(), dfu.clone(), ipad.clone()]) {
            OnUsb::Several(devices) => assert_eq!(devices.len(), 3),
            other => panic!("{other:?}"),
        }
        // m1n1, recovery and Pongo count as much as iOS does.
        for mode in [Mode::M1n1, Mode::Recovery, Mode::Pongo, Mode::Dfu, Mode::Linux] {
            let other = on_port(mode, "0x2100000", "x", None, (mode == Mode::Linux).then_some(System::Installed));
            assert!(matches!(on_usb(&[phone.clone(), other]), OnUsb::Several(_)), "{mode:?}");
        }
        // One Apple device: that one (its port pins the run).
        let one = |listed: &[orchard_usb::Device]| match on_usb(listed) {
            OnUsb::One(d) => Some(d.location),
            _ => None,
        };
        assert_eq!(one(std::slice::from_ref(&phone)).as_deref(), Some("0x1100000"));
        // A Linux gadget that is not an Orchard system is no Apple device.
        let gadget = on_port(Mode::Linux, "0x4100000", "Gadget", None, None);
        assert_eq!(one(&[phone.clone(), gadget.clone()]).as_deref(), Some("0x1100000"));
        assert!(matches!(on_usb(&[gadget]), OnUsb::Nothing));
        assert!(matches!(on_usb(&[]), OnUsb::Nothing));
        // The list says what each runs, where, and the ECID where USB says it.
        assert_eq!(usb_line(&phone), "iPhone · ios · at 0x1100000");
        assert_eq!(usb_line(&dfu), "Apple device · dfu · at 0x2100000 · ECID 12345678abcd");
        assert_eq!(usb_line(&ipad), "Omarchy · linux · at 0x3100000");
    }

    #[test]
    fn the_splitting_line_shows_the_released_part_the_running_step_and_the_rest() {
        // T.4b's moment: 25.8 of 68 GB released, a step of about 5 GB running.
        let gb = 1_000_000_000u64;
        let p = orchard_flow::SplitProgress {
            before_bytes: 128 * gb,
            target_bytes: 60 * gb,
            measured_bytes: 128 * gb - 25_800_000_000,
            step_target_bytes: Some(128 * gb - 30_800_000_000),
            confirmed_at: None,
            started_at: None,
        };
        let line = shrink_line("Shrink iPadOS", &p, None);
        let text: String = line.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, "Shrink iPadOS  ███████▒░░░░░░░░░░░░  37%  25.8 of 68 GB released");
        let cells = text.chars().filter(|c| matches!(c, '█' | '▒' | '░')).count();
        assert_eq!(cells, SHRINK_BAR);
        // With the spinner and the time it still fits 80 columns.
        assert!(text.chars().count() + "⠹ ".len() + "  74:03".len() <= 80);
        // Nothing released yet; all of it released.
        let start = orchard_flow::SplitProgress { measured_bytes: 128 * gb, ..p };
        let text: String = shrink_line("Shrink iPadOS", &start, None).iter().map(|(t, _)| t.as_str()).collect();
        assert!(text.starts_with("Shrink iPadOS  ▒▒▒▒▒▒▒▒▒░") && text.contains("  0%  0 of 68 GB released"), "{text}");
        let done = orchard_flow::SplitProgress { measured_bytes: 60 * gb, step_target_bytes: None, ..p };
        let text: String = shrink_line("Shrink iPadOS", &done, None).iter().map(|(t, _)| t.as_str()).collect();
        assert!(text.contains(&"█".repeat(SHRINK_BAR)) && text.contains("100%  68 of 68 GB released"), "{text}");
    }
}
