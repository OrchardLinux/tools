//! `resize`: gets Resize APFS, the app that resizes iPadOS, onto the device
//! and running, by an access route. The person does the rest in the app.
use super::prompts::{Ui, LEFT};
use crate::args::Global;
use crate::output::{self, Output, Report};
use orchard_boards::catalog::Catalog;
use orchard_boards::routes::{self, Kind};
use orchard_cache::{Code, Error, Result};
use orchard_device::select::Selector;
use orchard_device::session::Session;
use orchard_runtime::access_checkra1n::Asked;
use orchard_runtime::driver::Options;
use orchard_usb::{Host, Mode};
use serde::Serialize;
use std::io::IsTerminal;
use std::time::{Duration, Instant};

/// Short forms of `--access ROUTE`.
#[derive(clap::Args)]
#[group(multiple = false)]
pub struct AccessFlags {
    /// Short for --access palera1n
    #[arg(long, conflicts_with = "access")]
    palera1n: bool,
    /// Short for --access checkra1n
    #[arg(long, conflicts_with = "access")]
    checkra1n: bool,
    /// Short for --access dopamine
    #[arg(long, conflicts_with = "access")]
    dopamine: bool,
    /// Short for --access amethyst
    #[arg(long, conflicts_with = "access")]
    amethyst: bool,
    /// Short for --access ramdisk
    #[arg(long, conflicts_with = "access")]
    ramdisk: bool,
}

#[derive(clap::Args)]
pub struct Args {
    /// Don't take a 32-bit device running iOS into kDFU: wait for it in pwned
    /// DFU mode, where your board (a Raspberry Pi Pico) opens it.
    #[arg(long)]
    no_kloader: bool,
    /// The access route (ramdisk, palera1n, checkra1n, dopamine, amethyst).
    /// With none named, the connected device's own: ramdisk on A7 to A10X
    /// with iOS 12 or later, which puts no app on the device (iOS is resized
    /// from Apple's restore system, without starting it); in a terminal the
    /// routes that fit are offered. The others put the Resize APFS app into
    /// iOS
    #[arg(long, value_name = "ROUTE")]
    access: Option<String>,
    #[command(flatten)]
    short: AccessFlags,
    /// dopamine: the Apple ID team to sign with, where Xcode is signed in to
    /// several
    #[arg(long, value_name = "ID")]
    team: Option<String>,
    /// dopamine: sign with xtool and an Apple ID it signs in to itself, also
    /// where Xcode has an account (Linux always signs this way)
    #[arg(long, conflicts_with = "team")]
    xtool: bool,
    /// ramdisk: the GB to free after iOS, 0 to give iOS the whole disk;
    /// asked for where not given
    #[arg(long, value_name = "GB")]
    size: Option<u32>,
    /// ramdisk: the partitions after iOS (an installed Linux) may be erased;
    /// every resize erases them
    #[arg(long)]
    erase_linux: bool,
    /// ramdisk, iOS 12 to 14: remove its system snapshot without asking,
    /// where it holds space. It can't be brought back
    #[arg(long)]
    remove_snapshot: bool,
    /// --ramdisk: a folder with the route's programs in place of the
    /// published ones (ramdisk/build.sh), and optionally kpf.bin
    #[arg(long, hide = true, value_name = "DIR")]
    ramdisk_files: Option<std::path::PathBuf>,
    /// --ramdisk: a Pongo to use instead of the release's, as `orchard run --pongo`
    #[arg(long, hide = true, value_name = "FILE")]
    pongo: Option<std::path::PathBuf>,
    /// Seconds to wait for the device in DFU mode
    #[arg(long, default_value = "0")]
    wait: u64,
    /// Go through the ramdisk's way with a pretend device: ramdisk, snapshot,
    /// linux (partitions that go) or full; touches nothing on USB
    #[arg(long, hide = true, value_enum, value_name = "CASE", num_args = 0..=1, require_equals = true, default_missing_value = "ramdisk")]
    demo: Option<crate::args::DemoResize>,
    /// Seconds iPadOS may take to start with the app
    #[arg(long, default_value = "300", value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// Why `orchard resize` does nothing on these devices, where every one of
/// them is one whose system takes all of its storage (board data `[install]
/// whole_device`): "Nothing on the Fire TV Stick to resize: Omarchy A takes
/// the whole stick." None where any of them has something to resize.
/// `system`: the system's name ([`system`]).
fn whole_device_refusal(devices: &[orchard_flow::Device], system: &str) -> Option<String> {
    let first = devices.first()?;
    if !devices.iter().all(|d| d.whole_device) {
        return None;
    }
    Some(orchard_flow::resize_refusal(first.model, system))
}

/// No system is chosen for a resize: the one that takes such a device
/// whole is orchard's own Omarchy A.
fn system() -> &'static str {
    orchard_flow::system_named().unwrap_or("Omarchy A")
}

pub fn run(global: &Global, args: &Args) -> Result<Output> {
    let started = Instant::now();
    let short = [(args.short.palera1n, "palera1n"), (args.short.checkra1n, "checkra1n"), (args.short.dopamine, "dopamine"), (args.short.amethyst, "amethyst"), (args.short.ramdisk, "ramdisk")];
    let named = args.access.as_deref().or(short.into_iter().find_map(|(set, name)| set.then_some(name)));

    // The ramdisk's way, and the choice of a way, are the flow's: one run
    // of the installer that only makes room. A way with an app, named or
    // chosen there, goes on below with the command's own lines.
    // The demo is the flow's and nothing else: it ends there, whatever
    // is chosen, and before this command reads its data, lists USB or
    // downloads anything.
    if args.demo.is_some() {
        if named.is_some_and(|route| route != "ramdisk") {
            return Err(super::flow_loop::left_demo());
        }
        return match by_flow(global, args, named.is_some(), started)? {
            Flowed::Done(output) => Ok(output),
            Flowed::Route(..) => Err(super::flow_loop::left_demo()),
        };
    }
    let data = global.data_dir()?;
    let catalog = Catalog::open(&data)?;
    // A device whose system takes all of its storage has nothing to give
    // up: refused before anything is touched. USB is only listed (a boot
    // ROM in download mode isn't asked who it is).
    let listed = orchard_usb::list().unwrap_or_default();
    if listed.iter().any(|d| matches!(d.mode, Mode::Brom | Mode::Preloader)) {
        if let Some(said) = whole_device_refusal(&orchard_runtime::download_boards(&catalog), system()) {
            return Err(Error::new(Code::Unsupported, said));
        }
    }
    // A way chosen in the flow is for the device chosen there: the
    // command's own part finds that one and no other.
    let mut only = global.clone();
    let route = match named.filter(|route| *route != "ramdisk") {
        Some(route) => route.to_owned(),
        None => match by_flow(global, args, named.is_some(), started)? {
            Flowed::Done(output) => return Ok(output),
            Flowed::Route(route, device) => {
                if global.device.ecid.is_none() && global.device.location.is_none() {
                    only.device.ecid = device;
                }
                route.to_owned()
            }
        },
    };
    let global = &only;
    orchard_cache::runlog::release_stderr();
    let route = route.as_str();
    let say = |message: &str| {
        output::progress(global, message);
        orchard_cache::runlog::shown("shown", message);
    };
    // What only the ramdisk route takes.
    if args.size.is_some() || args.erase_linux || args.ramdisk_files.is_some() || args.pongo.is_some() {
        return Err(Error::new(Code::InvalidInput, format!("--size, --erase-linux and the ramdisk's own options go with --ramdisk: by the {route} route the resize is done in the app")));
    }
    let routes = routes::read(&catalog)?;
    routes.named(Kind::Access, route)?;
    if !matches!(route, "palera1n" | "checkra1n" | "dopamine" | "amethyst") {
        return Err(Error::new(Code::Unsupported, format!("this version does not run the {route} access route")));
    }
    // checkra1n's session ends when the person says so: that needs a terminal.
    if route == "checkra1n" && !std::io::stdin().is_terminal() {
        return Err(Error::new(Code::Unsupported, "the checkra1n route takes the app off the device when you say you are done, which needs a terminal"));
    }

    let (events, _log) = std::sync::mpsc::channel();
    let mut options = Options::new(orchard_flow::App::Installer);
    options.data = Some(data);
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    let executor = options.executor(events)?;

    // Everything is made before the device is touched.
    say("Fetching Resize APFS");
    let app = orchard_runtime::resize_app::latest(&executor)?;
    let overlay = match route {
        "palera1n" => {
            say(&format!("Resize APFS {}: {}", app.version, orchard_flow::for_device("preparing iPadOS")));
            Some(app.overlay(&executor)?)
        }
        _ => None,
    };
    if route == "checkra1n" && app.older.is_none() {
        return Err(Error::new(Code::NotFound, format!("Resize APFS {} has no build for iOS 12 to 14", app.version)));
    }

    if route == "dopamine" {
        return dopamine(&executor, &app, args, &global.selector(None), &say, started);
    }
    if route == "amethyst" {
        return amethyst(&executor, &app, args, &global.selector(None), &say, started);
    }
    // No device in DFU mode yet: the way there, on the flow's steps for a
    // person at the terminal; a script waits for it.
    let there = super::run::find_in(global, Duration::ZERO, false);
    let found = match there {
        Err(e) if e.code == Code::NoDevice => {
            if super::term::interactive() && !global.json {
                let ui = Ui::start("orchard resize", false);
                match super::flow_loop::into_dfu(&ui, global, args.wait, true, false).0 {
                    super::flow_loop::Ended::Done => {}
                    ended => {
                        if let super::flow_loop::Ended::Failed(e) = &ended {
                            ui.failed(e);
                        }
                        drop(ui);
                        std::process::exit(ended.status().into())
                    }
                }
            } else {
                say("Put it into DFU mode now");
            }
            super::run::find_in(global, Duration::from_secs(if args.wait == 0 { WAIT } else { args.wait }), false)?
        }
        there => there?,
    };
    // DFU mode names its board: one whose system takes all of it is refused
    // before the session starts.
    if let Some(said) = orchard_runtime::identify(&catalog, &found).and_then(|seen| whole_device_refusal(std::slice::from_ref(&seen.device), system())) {
        return Err(Error::new(Code::Unsupported, said));
    }
    let selector = Selector { ecid: found.identity.ecid.clone(), location: Some(found.location.clone()), mode: Some(Mode::Dfu), ..Default::default() };
    let mut session = Session::start(Host, &selector, None)?;
    let seen = orchard_runtime::identify(&catalog, session.device())
        .filter(|seen| !seen.device.board.is_empty())
        .ok_or_else(|| Error::new(Code::Unsupported, "the device in DFU mode is no board the data knows"))?;
    let board = catalog.board(&seen.device.board)?;
    let chip = catalog.board_chip(&board)?;
    if !routes.reaches(Kind::Access, route, &chip)? {
        return Err(Error::new(Code::Unsupported, format!("{route} does not work on the {} chip", chip.name)));
    }
    // palera1n on the A11: the same condition as the ramdisk route's.
    if route == "palera1n" && chip.soc == "t8015" {
        a11_passcode_question(None, &Ui::start("orchard resize", global.json))?;
    }
    say(&format!("{} at {}", seen.device.name, session.device().location));
    // From here on the lines name the device's own system (iOS on an iPhone).
    orchard_flow::set_device_model(seen.device.model);

    if let Some(overlay) = &overlay {
        say(orchard_flow::for_device("Starting iPadOS with Resize APFS"));
        orchard_runtime::chain::boot_ipados_with(&executor, &mut session, overlay)?;
        session.wait_for(Mode::Normal, Duration::from_secs(args.timeout))?;
        return Ok(Started { board: board.name, route: route.to_owned(), version: app.version, seconds: started.elapsed().as_secs_f64(), removed: false, unchanged: false, said: false }.into());
    }
    // checkra1n: the session holds the device while checkra1n and iOS run;
    // the app is there until the person says they are done.
    let older = app.older.as_ref().expect("checked above");
    // Lines come from a reader thread, so the wait for one can also watch for
    // a device that restarted without checkra1n.
    let (lines, typed) = std::sync::mpsc::channel::<std::io::Result<String>>();
    std::thread::spawn(move || loop {
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line).map(|n| if n == 0 { String::new() } else { line });
        let end = !matches!(&read, Ok(l) if !l.is_empty());
        if lines.send(read).is_err() || end {
            return;
        }
    });
    let mut done = |gone: &dyn Fn() -> bool| -> Result<Asked> {
        loop {
            eprint!("When you are done, type done and press Enter to take Resize APFS off the device: ");
            let line = loop {
                match typed.recv_timeout(Duration::from_secs(2)) {
                    Ok(line) => break line?,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) if gone() => {
                        eprintln!();
                        return Ok(Asked::Restarted);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break String::new(),
                }
            };
            if line.is_empty() {
                return Err(Error::new(Code::Refused, "the terminal closed; Resize APFS stays on the device until the next session removes it"));
            }
            if line.trim().eq_ignore_ascii_case("done") {
                return Ok(Asked::Done);
            }
            eprintln!("Resize APFS stays on the device.");
        }
    };
    orchard_runtime::access_checkra1n::run(&executor, &chip.soc, older, &say, &mut done)?;
    drop(session);
    Ok(Started { board: board.name, route: route.to_owned(), version: app.version, seconds: started.elapsed().as_secs_f64(), removed: true, unchanged: false, said: false }.into())
}

/// How the flow's part of a resize ended.
enum Flowed {
    Done(Output),
    /// Another way than the ramdisk was chosen: its name for `--access`.
    /// And the device it was chosen for, as the flow names it.
    Route(&'static str, Option<String>),
}

/// The scripted device of a case, set before the driver starts.
fn demo_case(case: crate::args::DemoResize) {
    // A demo is on: nothing real is touched from here.
    #[cfg(debug_assertions)]
    orchard_runtime::demo::seal();
    use crate::args::DemoResize::*;
    match case {
        Ramdisk => {}
        Snapshot => std::env::set_var("ORCHARD_DEMO_SNAPSHOT", "1"),
        Linux => std::env::set_var("ORCHARD_DEMO_EXISTING", "1"),
        Full => std::env::set_var("ORCHARD_DEMO_SMALL", "1"),
        Interrupted => std::env::set_var("ORCHARD_DEMO_SPLIT", "interrupted"),
        Missed => std::env::set_var("ORCHARD_DEMO_FAILS", "1"),
        Retry => std::env::set_var("ORCHARD_DEMO_START", "fails"),
    }
}

/// The device, the way to make room and, for the ramdisk, the whole
/// resize: the installer's flow for a run that only makes room, drawn by
/// the loop every command shares. `ramdisk`: that way was named.
fn by_flow(global: &Global, args: &Args, ramdisk: bool, started: Instant) -> Result<Flowed> {
    use super::flow_loop::{self, Ended};
    use super::flow_view::{Answers, EndsAt, Program};
    use orchard_flow::{App, Helper};
    if args.demo.is_some() && !cfg!(debug_assertions) {
        return Err(Error::new(Code::Unsupported, "the demo is only in development builds"));
    }
    if let Some(files) = &args.ramdisk_files {
        // Before any thread of the run starts: the driver reads them there.
        unsafe { std::env::set_var("ORCHARD_RAMDISK_FILES", files) };
    }
    if let Some(pongo) = &args.pongo {
        unsafe { std::env::set_var("ORCHARD_PONGO", pongo) };
    }
    if let Some(case) = args.demo {
        demo_case(case);
    }
    let person = super::term::interactive() && !global.json;
    let ui = Ui::start("orchard resize", global.json);
    // The program's ways of asking; the way named, where one was.
    let options = orchard_flow::Options {
        helper: ramdisk.then_some(Helper::Ramdisk),
        only_room: true,
        kloader: !args.no_kloader,
        wait_for_start: true,
        restart_linux: true,
        asks_linux_password: true,
        recommend_named: true,
        asks_passcode_history: true,
        leaves_recovery: true,
        reconnects: true,
        picks_device: true,
        quiet_fetches: true,
        ..Default::default()
    };
    let mut driver = super::install::driver_options(App::Installer, global, None, None, None, false, None, None, None, None, options);
    // --timeout bounds the ramdisk's start, and `orchard ramdisk-shell`
    // finds the token of the ramdisk this run starts.
    driver.ramdisk_start = Duration::from_secs(args.timeout);
    if args.demo.is_none() {
        let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
        driver.ramdisk_token = Some(super::ramdisk_shell::token_file(&store));
    }
    let answers = Answers { split: args.size.map(Some), remove_snapshot: args.remove_snapshot, erase_linux: args.erase_linux, access: ramdisk.then_some(Helper::Ramdisk), script: !person, ..Default::default() };
    let program = Program { app: App::Installer, answers, ends: EndsAt::Room, demo: args.demo.is_some(), ready: 0 };
    let (ended, flow) = flow_loop::play(&ui, &program, driver, args.wait);
    match ended {
        Ended::Done => {
            let board = flow.state.device().map(|device| device.board.clone()).unwrap_or_default();
            Ok(Flowed::Done(Started { board, route: "ramdisk".into(), version: String::new(), seconds: started.elapsed().as_secs_f64(), removed: false, unchanged: flow.split_unchanged, said: person }.into()))
        }
        Ended::Route(helper) => {
            let route = match helper {
                Helper::Palera1n => "palera1n",
                Helper::Checkra1n => "checkra1n",
                Helper::Dopamine => "dopamine",
                Helper::Amethyst => "amethyst",
                Helper::Ramdisk => "ramdisk",
            };
            Ok(Flowed::Route(route, flow.state.device().map(|device| device.id.0.clone()).filter(|id| !id.is_empty())))
        }
        // Said in the frame, and ended with the status every command has
        // for it; a script gets the error as its result.
        Ended::Failed(e) if !person => Err(e),
        ended => {
            if let Ended::Failed(e) = &ended {
                ui.failed(e);
            }
            drop(ui);
            std::process::exit(ended.status().into())
        }
    }
}

/// How long a device is waited for where --wait doesn't say.
const WAIT: u64 = 600;

/// The person left a question.
fn left() -> Error {
    Error::new(Code::Refused, LEFT)
}

#[derive(Serialize)]
struct Started {
    board: String,
    route: String,
    version: String,
    seconds: f64,
    /// The checkra1n session is over and the app is off the device again.
    removed: bool,
    /// ramdisk: the storage was split as chosen already.
    unchanged: bool,
    /// The terminal showed how it ended already.
    #[serde(skip)]
    said: bool,
}

impl Report for Started {
    fn human(&self) -> Vec<u8> {
        if self.said {
            return Vec::new();
        }
        if self.removed {
            return format!("Resize APFS {} is off {} again ({}).\n", self.version, self.board, self.route).into_bytes();
        }
        // The ramdisk route puts no app on the device.
        if self.route == "ramdisk" && self.unchanged {
            return format!("Nothing was changed on {}: it was split like this already. iOS is starting again.\n", self.board).into_bytes();
        }
        if self.route == "ramdisk" {
            return format!("iOS on {} was resized from Apple's restore ramdisk ({:.0} s) and is starting again.\n", self.board, self.seconds).into_bytes();
        }
        format!(
            "{} is starting on {} with Resize APFS {} ({}, {:.0} s)\nUnlock the device: Resize APFS appears on the Home Screen within a minute.\n",
            orchard_flow::device_os(), self.board, self.version, self.route, self.seconds
        )
        .into_bytes()
    }
}

/// The route without DFU: the device runs iOS, unlocked, with Developer
/// Mode on. The app is installed for good, and gets access by itself when
/// it is opened.
fn dopamine(executor: &orchard_runtime::exec::Executor, app: &orchard_runtime::resize_app::App, args: &Args, device: &orchard_device::select::Selector, say: &dyn Fn(&str), started: Instant) -> Result<Output> {
    use orchard_runtime::access_dopamine;
    let access = app.access.as_ref().ok_or_else(|| Error::new(Code::NotFound, format!("Resize APFS {} has no build for the route without DFU", app.version)))?;
    let udid = access_dopamine::device(device)?;
    // Xcode's account where there is one, else xtool with its own sign-in.
    let teams = match cfg!(target_os = "macos") && !args.xtool {
        true => {
            let work = std::env::temp_dir().join(format!("orchard-teams-{}", std::process::id()));
            std::fs::create_dir_all(&work)?;
            let teams = access_dopamine::teams(&work);
            let _ = std::fs::remove_dir_all(&work);
            teams?
        }
        false => Vec::new(),
    };
    let signer = match (&args.team, teams.as_slice()) {
        (Some(id), _) => {
            let team = teams.iter().find(|(team, _)| team.eq_ignore_ascii_case(id)).ok_or_else(|| Error::new(Code::NotFound, format!("Xcode is not signed in to a team {id}")))?;
            say(&format!("Signing with the Apple ID Xcode is signed in to ({})", team.1));
            access_dopamine::Signer::Xcode { team: team.0.clone() }
        }
        (None, [one]) => {
            say(&format!("Signing with the Apple ID Xcode is signed in to ({})", one.1));
            access_dopamine::Signer::Xcode { team: one.0.clone() }
        }
        (None, []) if access_dopamine::xtool_here() => {
            say("Signing with xtool and your Apple ID");
            access_dopamine::Signer::Xtool
        }
        (None, []) => return Err(Error::new(Code::Unsupported, "nothing on this computer signs the app: xtool publishes no build for it")),
        (None, several) => {
            let names: Vec<String> = several.iter().map(|(id, name)| format!("{id} ({name})")).collect();
            return Err(Error::new(Code::Ambiguous, "Xcode is signed in to several teams").hint(format!("choose one with --team, or sign with --xtool: {}", names.join(", "))));
        }
    };
    // Developer Mode comes after the install: iOS lists that setting only
    // once an app signed this way is on the device.
    access_dopamine::install(executor, access, &signer, &udid, access_dopamine::RESIZE_APFS, say)?;
    Ok(Installed { version: app.version.clone(), seconds: started.elapsed().as_secs_f64(), developer_mode: true }.into())
}

/// The route without DFU on iOS 12.0 to 13.7: as [`dopamine`], with the
/// pinned Amethyst, always signed by xtool (Xcode builds nothing for iOS 12
/// and 13), and without Developer Mode, which those versions do not have.
fn amethyst(executor: &orchard_runtime::exec::Executor, app: &orchard_runtime::resize_app::App, args: &Args, device: &orchard_device::select::Selector, say: &dyn Fn(&str), started: Instant) -> Result<Output> {
    use orchard_runtime::access_dopamine;
    if args.team.is_some() {
        return Err(Error::new(Code::Unsupported, "the amethyst route signs with xtool: Xcode builds nothing for iOS 12 and 13"));
    }
    let access = app.amethyst.as_ref().ok_or_else(|| Error::new(Code::NotFound, format!("Resize APFS {} has no build for the amethyst route", app.version)))?;
    if !access_dopamine::xtool_here() {
        return Err(Error::new(Code::Unsupported, "nothing on this computer signs the app: xtool publishes no build for it"));
    }
    let udid = access_dopamine::device(device)?;
    say("Signing with xtool and your Apple ID");
    access_dopamine::install_into(executor, access_dopamine::Host::Amethyst, access, &access_dopamine::Signer::Xtool, &udid, access_dopamine::RESIZE_APFS, say)?;
    Ok(Installed { version: app.version.clone(), seconds: started.elapsed().as_secs_f64(), developer_mode: false }.into())
}

#[derive(Serialize)]
struct Installed {
    version: String,
    seconds: f64,
    /// iOS 15 and later: Developer Mode must be on (the dopamine route).
    developer_mode: bool,
}

impl Report for Installed {
    fn human(&self) -> Vec<u8> {
        if !self.developer_mode {
            return format!(
                "Resize APFS {} is installed ({:.0} s).\n\
                 Trust your Apple ID on the device: Settings > General > Profiles & Device Management.\n\
                 Then open Resize APFS and tap Continue. The first time, the device restarts once: open Resize APFS \
                 again when it is back and tap Continue again. Then the screen restarts; unlock the device when it comes back.\n\
                 A free Apple ID signs the app for 7 days: run this again when it stops opening.\n",
                self.version, self.seconds
            )
            .into_bytes();
        }
        format!(
            "Resize APFS {} is installed ({:.0} s).\n\
             Turn on Developer Mode on the device: Settings > Privacy & Security > Developer Mode \
             (it appears now that Resize APFS is installed), then restart it and confirm \"Turn On\". \
             If it is already on, skip this.\n\
             Then trust your Apple ID: Settings > General > VPN & Device Management.\n\
             Then open Resize APFS and tap Continue. The screen restarts once; unlock the device when it comes back.\n\
             A free Apple ID signs the app for 7 days: run this again when it stops opening.\n",
            self.version, self.seconds
        )
        .into_bytes()
    }
}

/// stdin and stdout piped to `port` on the device `udid`, until either side
/// closes: what `ssh` runs as its ProxyCommand to reach a device over the cable.
/// `orchard usbmuxd`: orchard's own usbmux server (Linux without
/// usbmuxd), which orchard starts detached itself; nothing on stdout.
pub fn usbmuxd() -> Result<Output> {
    orchard_runtime::usbmux::serve_own()?;
    std::process::exit(0)
}

pub fn usbmux_proxy(port: u16, udid: &str) -> Result<Output> {
    orchard_runtime::usbmux::proxy(port, udid)?;
    std::process::exit(0)
}

/// The A11 (iPhone 8, 8 Plus, X): its Secure Enclave unlocks the data volume
/// in a boot of ours only when no passcode was set since the last restore.
/// One set right now is read off the phone (`now`, while iOS runs) and
/// refused; the history can't be read, so the owner is asked. The same goes
/// for palera1n there. An iPhone 8 with a passcode set once and removed
/// came back unharmed from both (2026-12-21); one with years of passcode
/// use lost its iOS on the ramdisk's earlier direct start (2026-12-20).
pub(super) fn a11_passcode_question(now: Option<bool>, ui: &Ui) -> Result<()> {
    if now == Some(true) {
        return Err(Error::new(Code::Refused, "this can't start on this iPhone while a passcode or Face ID / Touch ID is set").hint("turn it off in Settings (Face ID / Touch ID & Passcode); nothing was changed"));
    }
    if !ui.asks() {
        return Err(Error::new(Code::InvalidInput, "on this iPhone the command asks about the passcode first, which needs a terminal: nothing was changed"));
    }
    ui.warn("If this iPhone had a passcode since its last restore, even one that was turned off again, iOS may stop starting and need a restore, which erases it.");
    let answers = [("Yes, or not sure".to_owned(), "leave".to_owned()), ("No, never".to_owned(), "go on".to_owned())];
    match ui.choose("Was a passcode set since the last restore?", &answers) {
        Some(1) => Ok(()),
        _ => Err(left()),
    }
}

#[cfg(test)]
mod whole_device_tests {
    use super::whole_device_refusal;
    use orchard_flow::{Device, DeviceId, Model, OsVersion, Routes, Sequence, Support};

    fn device(model: Model, whole_device: bool) -> Device {
        Device { id: DeviceId("e".into()), board: "x".into(), name: "X".into(), model, sequence: Sequence::Cable, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: true, a11: false, passcode: None, whole_device }
    }

    #[test]
    fn a_device_its_system_takes_whole_has_nothing_to_resize() {
        assert_eq!(
            whole_device_refusal(&[device(Model::FireTvStick, true)], "Omarchy A").as_deref(),
            Some("Nothing on the Fire TV Stick to resize: Omarchy A takes the whole stick.")
        );
        // Every other device resizes as before.
        assert_eq!(whole_device_refusal(&[device(Model::IpadHome, false)], "Omarchy A"), None);
        assert_eq!(whole_device_refusal(&[device(Model::FireTvStick, true), device(Model::IpadHome, false)], "Omarchy A"), None);
        assert_eq!(whole_device_refusal(&[], "Omarchy A"), None);
    }
}
