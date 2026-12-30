//! `resize`: gets Resize APFS, the app that resizes iPadOS, onto the device
//! and running, by an access route. The person does the rest in the app.
use super::device_step::{choose_device, Found};
use super::prompts::{spoken, Ui, LEFT, RECOMMENDED};
use super::split_bar::{in_gb, Chosen, GB};
use super::storage::{Adds, Marked, Storage};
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
    let ui = Ui::start("orchard resize", global.json);
    end_on_interrupt();
    let guided = || -> Result<Step> {
        // The routes with an app find their device themselves.
        if let Some(route) = named.filter(|route| *route != "ramdisk") {
            return Ok(Step::App(route.to_owned(), global.clone()));
        }
        let found = choose_device(global, &catalog, args.wait, &ui)?;
        let mut only = global.clone();
        only.device = crate::args::DeviceArgs { location: Some(found.usb.location.clone()), ..Default::default() };
        match named.map_or_else(|| choose_route(&found, &ui), |_| Ok("ramdisk"))? {
            "ramdisk" => {
                let wanted = Wanted {
                    files: args.ramdisk_files.as_deref(),
                    pongo: args.pongo.clone(),
                    wait: args.wait,
                    timeout: args.timeout,
                    size: args.size,
                    erase_linux: args.erase_linux,
                    remove_snapshot: args.remove_snapshot,
                    adds: None,
                    erases: None,
                };
                let Resized { board, os, ended } = ramdisk(&only, &wanted, &catalog, &ui, &found)?;
                if ui.asks() {
                    ui.end(&format!("Your {} is restarting into {os}", orchard_flow::device_word()));
                }
                Ok(Step::Done(Started { board, route: "ramdisk".into(), version: String::new(), seconds: started.elapsed().as_secs_f64(), removed: false, unchanged: matches!(ended, Ended::Split(false)), said: ui.asks() }.into()))
            }
            route => {
                if matches!(route, "palera1n" | "checkra1n") {
                    super::device_step::only_one(&ui, global, &catalog, &found.usb, &found.name())?;
                }
                Ok(Step::App(route.to_owned(), only))
            }
        }
    };
    let step = guided().inspect_err(|e| ui.failed(e))?;
    let (route, global) = match step {
        Step::Done(output) => return Ok(output),
        Step::App(route, global) => (route, global),
    };
    // From here on the route prints its own lines.
    drop(ui);
    orchard_cache::runlog::release_stderr();
    let (route, global) = (route.as_str(), &global);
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
    // No device in DFU mode yet: the guided way there, as for the ramdisk.
    let found = into_dfu(global, args.wait, false, &say)?;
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

/// How a run goes on once the device and the access method are chosen.
enum Step {
    Done(Output),
    /// The named route puts an app on the device, with the global flags
    /// kept to that device.
    App(String, Global),
}

/// The person left a question.
fn left() -> Error {
    Error::new(Code::Refused, LEFT)
}

/// A route's name in the question, and what `--access` takes.
pub(super) fn route_names(helper: orchard_flow::Helper) -> (&'static str, &'static str) {
    use orchard_flow::Helper;
    match helper {
        Helper::Ramdisk => ("Ramdisk", "ramdisk"),
        Helper::Palera1n => ("palera1n", "palera1n"),
        Helper::Checkra1n => ("checkra1n", "checkra1n"),
        Helper::Dopamine => ("Dopamine", "dopamine"),
        Helper::Amethyst => ("Amethyst", "amethyst"),
    }
}

/// The routes that can resize `device`, the recommended one first: the
/// ramdisk, except on the A11 (the installer's own rule there,
/// `rules::default_helper`). The others follow in the data's order. On the A11 the ramdisk route is among them though the data
/// doesn't list it there: it asks about the passcode before it starts.
pub(super) fn route_choices(device: &orchard_flow::Device) -> Vec<orchard_flow::Helper> {
    use orchard_flow::rules::{self, Fit};
    use orchard_flow::Helper;
    let mut fitting: Vec<Helper> = device.routes.access.iter().map(|a| a.helper).filter(|h| rules::helper_fit(device, *h) != Fit::No).collect();
    if device.a11 && !fitting.contains(&Helper::Ramdisk) {
        fitting.push(Helper::Ramdisk);
    }
    let first = match fitting.contains(&Helper::Ramdisk) && !device.a11 {
        true => Some(Helper::Ramdisk),
        false => rules::default_helper(device),
    };
    if let Some(default) = first.filter(|d| fitting.contains(d)) {
        fitting.retain(|h| *h != default);
        fitting.insert(0, default);
    }
    fitting
}

/// The iOS versions a route works on: "iOS 12 to 14", "iOS 15 or later".
fn works_on(versions: &[(orchard_flow::Version, Option<orchard_flow::Version>)]) -> Option<String> {
    let os = if orchard_flow::device_os() == "tvOS" { "tvOS" } else { "iOS" };
    let first = versions.iter().map(|v| v.0).min()?.0;
    // An open end counts as the last.
    let last = versions.iter().map(|v| v.1.map(|end| end.0)).reduce(|a, b| a.zip(b).map(|(a, b)| a.max(b)))?;
    Some(match last {
        None => format!("{os} {first} or later"),
        Some(last) if last == first => format!("{os} {first}"),
        Some(last) => format!("{os} {first} to {last}"),
    })
}

/// What a person needs for a route, as the question says it.
fn needs(helper: orchard_flow::Helper) -> &'static str {
    use orchard_flow::Helper;
    match helper {
        Helper::Ramdisk | Helper::Palera1n | Helper::Checkra1n => "DFU",
        Helper::Dopamine | Helper::Amethyst => "Apple ID, app",
    }
}

/// The access route for a resize that names none: the one chosen among
/// those that fit the device, or its default where nobody is asked.
fn choose_route(found: &Found, ui: &Ui) -> Result<&'static str> {
    // One that doesn't say what it is can only be started from DFU mode,
    // where it does; one in our ramdisk goes on there.
    let Some(device) = found.device.as_ref().filter(|_| found.ramdisk.is_none()) else { return Ok("ramdisk") };
    orchard_flow::set_device_model(device.model);
    ask_route(ui, device, found.ios.is_some()).map(|helper| route_names(helper).1)
}

/// How `device` is resized: asked where more than one way fits it, the same
/// question in `orchard resize` and in an install. `runs`: its own system
/// runs and says its version.
pub(super) fn ask_route(ui: &Ui, device: &orchard_flow::Device, runs: bool) -> Result<orchard_flow::Helper> {
    let mut choices = route_choices(device);
    if !runs {
        // An app is put on a running iOS only.
        choices.retain(|h| needs(*h) == "DFU");
    }
    let Some(first) = choices.first() else {
        return Err(Error::new(Code::Unsupported, format!("nothing resizes this {} with the {} it runs", device.name, orchard_flow::device_os())));
    };
    if choices.len() == 1 || !ui.asks() {
        ui.say(&format!("Access by {}", route_names(*first).0));
        return Ok(*first);
    }
    // One in DFU or recovery mode doesn't say which iOS it has: the person
    // sees which one each method is for.
    let hint = |helper: orchard_flow::Helper| {
        let versions = device.routes.access.iter().find(|a| a.helper == helper).map(|a| a.versions.as_slice()).unwrap_or_default();
        (!runs).then(|| works_on(versions)).flatten().unwrap_or_else(|| needs(helper).to_owned())
    };
    let rows: Vec<(String, String)> = choices
        .iter()
        .enumerate()
        .map(|(i, h)| (format!("{}{}", route_names(*h).0, if i == 0 { RECOMMENDED } else { "" }), hint(*h)))
        .collect();
    ui.choose("Access method", &rows).map(|index| choices[index]).ok_or_else(left)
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

/// What the ramdisk route is asked for.
#[derive(Default)]
pub(super) struct Wanted<'a> {
    /// `--ramdisk-files` and `--pongo`.
    pub files: Option<&'a std::path::Path>,
    pub pongo: Option<std::path::PathBuf>,
    /// Seconds to wait for DFU mode, and for the ramdisk to start.
    pub wait: u64,
    pub timeout: u64,
    /// The answers a script gives: the GB to free, and what may go.
    pub size: Option<u32>,
    pub erase_linux: bool,
    pub remove_snapshot: bool,
    /// The system an install puts into the space made.
    pub adds: Option<(&'a str, orchard_flow::Space)>,
    /// Asks, where the system has no room beside the device's own, whether
    /// that one is erased; what was named, where it was approved.
    pub erases: Option<&'a dyn Fn(&orchard_flow::Layout) -> Option<Vec<String>>>,
}

/// How the storage step ended.
pub(super) enum Ended {
    /// Whether anything was done: not where the storage was so already.
    Split(bool),
    /// Nothing was: the device's own system is erased instead, as approved.
    Erase(Vec<String>),
}

/// How the resize ended; the device restarts into its own system.
pub(super) struct Resized {
    pub board: String,
    pub os: String,
    pub ended: Ended,
}

/// The device in the ramdisk, and the worker that talks to it there.
pub(super) struct There {
    pub jobs: std::sync::mpsc::Sender<orchard_runtime::companion::Job>,
    pub heard: std::sync::mpsc::Receiver<orchard_flow::Event>,
    /// The ramdisk's own log, on this computer.
    pub log: std::path::PathBuf,
    /// Gives the resize up; false where the device wasn't found.
    pub cancel: Box<dyn Fn() -> Result<bool>>,
}

/// The ramdisk route: starts Apple's restore ramdisk with our program and
/// runs the installer's split on it (the companion worker, as the installers
/// drive it), then restarts the device into iOS. `global` is kept to the
/// device's place on USB. `orchard install` makes its room the same way.
pub(super) fn ramdisk(global: &Global, wanted: &Wanted, catalog: &Catalog, ui: &Ui, found: &Found) -> Result<Resized> {
    let (there, device) = into_ramdisk(global, wanted, catalog, ui, found)?;
    let board = catalog.board(&device.board)?.name;
    // From here on the lines name the device as it is: an iPad with iPadOS,
    // an iPhone or iPod touch with iOS, an Apple TV with tvOS. They are
    // written for an iPad (orchard_flow::for_device).
    orchard_flow::set_device_model(device.model);
    let os = system_of(found);
    let ended = split(&there, wanted, ui, &os)?;
    Ok(Resized { board, os, ended })
}

/// What it runs, as the list of devices said it (an old iPad has iOS).
pub(super) fn system_of(found: &Found) -> String {
    found.ios.as_ref().map(|_| found.runs()).and_then(|runs| runs.split(' ').next().map(str::to_owned)).unwrap_or_else(|| orchard_flow::device_os().to_owned())
}

/// Runs a start, and says when the device got lost on the way: a replug
/// brings it back.
fn replugged<T>(ui: &Ui, heard: std::sync::mpsc::Receiver<orchard_flow::Event>, start: impl FnOnce() -> T) -> T {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let over = &over;
        scope.spawn(move || {
            while !over.load(Ordering::SeqCst) {
                match heard.recv_timeout(Duration::from_millis(200)) {
                    Ok(orchard_flow::Event::BootStalled) => {
                        ui.warn(orchard_flow::for_device(super::prompts::REPLUG));
                        ui.now(orchard_flow::for_device("Waiting for your iPad"));
                    }
                    Ok(orchard_flow::Event::BootResumed) => ui.now("Starting the ramdisk"),
                    Err(RecvTimeoutError::Disconnected) => return,
                    Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                }
            }
        });
        // Also when it panics: the scope waits for the thread.
        struct Over<'a>(&'a AtomicBool);
        impl Drop for Over<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _over = Over(over);
        start()
    })
}

/// Takes the device into the ramdisk, or goes on in the one an earlier run
/// started.
fn into_ramdisk(global: &Global, wanted: &Wanted, catalog: &Catalog, ui: &Ui, found: &Found) -> Result<(There, orchard_flow::Device)> {
    use orchard_runtime::companion::{self, Job};
    use orchard_runtime::ramdisk_access as access;
    // The run log: this command's lines, the start's steps and what USB
    // shows meanwhile.
    if !ui.asks() && orchard_cache::runlog::start("resize", &super::run_title()).is_some() {
        orchard_runtime::session_log::computer();
    }
    let say = |text: &str| ui.say(text);
    let files = wanted.files;
    let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
    let (events, heard) = std::sync::mpsc::channel();
    let mut options = Options::new(orchard_flow::App::Installer);
    options.data = Some(global.data_dir()?);
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    if wanted.pongo.is_some() {
        options.pongo = wanted.pongo.clone();
    }
    let executor = options.executor(events)?;
    if let Some(device) = &found.device {
        orchard_flow::set_device_model(device.model);
    }
    let soc = |device: &orchard_flow::Device| catalog.board(&device.board).and_then(|board| catalog.board_chip(&board)).map(|chip| chip.soc).unwrap_or_default();

    let mut going_on = None;
    // A ramdisk of ours still running, from a run that ended or lost its
    // terminal: with the token kept for the device this run goes on there.
    if let (Some(status), Some(device), Some(udid)) = (&found.ramdisk, &found.device, &found.usb.identity.udid) {
        let working = status.operation.as_deref() == Some("running");
        match access::saved_token(executor.cache(), &status.ecid) {
            // Another computer started it: nothing there can be changed from here.
            None if working => {
                return Err(Error::new(Code::Locked, format!("{} is being resized, started from another computer", device.name)).hint("leave it connected; it can be restarted into iOS when the resize is over"));
            }
            None => {
                access::restart(socket, udid)?;
                return Err(Error::new(Code::Refused, format!("{} was in a ramdisk another computer started: it restarts into iOS now", device.name)).hint("run the command again when iOS is up"));
            }
            Some(token) => {
                say(&format!("{} is still in the ramdisk of an earlier run", device.name));
                going_on = Some((udid.clone(), token, device.clone()));
            }
        }
    }
    let (udid, token, device) = match going_on {
        Some(there) => there,
        None => {
            // The A11's question is asked once, as early as the chip is known.
            let mut a11_asked = false;
            if let Some(device) = &found.device {
                if soc(device) == "t8015" {
                    a11_passcode_question(device.passcode, ui)?;
                    access::confirm_a11();
                    a11_asked = true;
                }
                if found.usb.mode != Mode::Pongo && access::through_pongo(&soc(device)) {
                    super::device_step::only_one(ui, global, catalog, &found.usb, &device.name)?;
                }
                // Downloaded before DFU mode, which some devices leave again
                // by themselves.
                fetch(global, catalog, device, ui)?;
            }
            // A device that already runs Pongo (put there by another loader)
            // is taken as it is: the ramdisk starts from that Pongo.
            let _watching = ui.watch(global.selector(None));
            let dfu = reach_dfu(global, wanted.wait, ui)?;
            if let (Some(asked), Some(dfu)) = (found.ios.as_ref().and_then(|a| a.ecid.as_deref()), dfu.identity.ecid.as_deref()) {
                if orchard_runtime::ecid_key(asked) != orchard_runtime::ecid_key(dfu) {
                    return Err(Error::new(Code::DeviceChanged, "the device in DFU mode is not the one that ran iOS"));
                }
            }
            let device = orchard_runtime::identify(catalog, &dfu)
                .filter(|seen| !seen.device.board.is_empty())
                .ok_or_else(|| Error::new(Code::Unsupported, "the device in DFU mode is no board the data knows"))?
                .device;
            orchard_flow::set_device_model(device.model);
            say(&format!("{} ({})", device.name, device.board));
            if soc(&device) == "t8015" && !a11_asked {
                a11_passcode_question(None, ui)?;
                access::confirm_a11();
            }
            // The log takes the board into its name here.
            orchard_cache::runlog::device(&device.board, &format!("{}, {:?} at {}", device.board, dfu.mode, dfu.location));
            if found.device.is_none() {
                fetch(global, catalog, &device, ui)?;
            }
            // Connected since, or the device is known only now.
            if dfu.mode != Mode::Pongo && access::through_pongo(&soc(&device)) {
                super::device_step::only_one(ui, global, catalog, &dfu, &device.name)?;
            }
            ui.now("Starting the ramdisk");
            let ramdisk = replugged(ui, heard, || access::start(&executor, &device, files, Duration::from_secs(wanted.timeout), &say))?;
            if let Some(hint) = &ramdisk.hint {
                // In a script `say` has printed it already.
                if ui.asks() {
                    ui.warn(hint);
                }
            }
            let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
            // orchard ramdisk-shell finds this boot's token there.
            std::fs::write(super::ramdisk_shell::token_file(&store), &ramdisk.token)?;
            (ramdisk.udid, ramdisk.token, device)
        }
    };
    let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
    ui.now("Reading the storage");

    let (events, heard) = std::sync::mpsc::channel();
    let logs = store.dir().join("logs");
    let jobs = companion::spawn(events, logs.clone());
    jobs.send(Job::Attach { udid: udid.clone(), device: device.clone(), token, port: orchard_boards::ramdisk::PROBE_PORT }).map_err(|_| worker_gone())?;
    let log = companion::log_file(&logs, &device.board, &udid);
    let (cache, ecid) = (executor.cache().to_owned(), device.id.0.clone());
    let cancel = Box::new(move || access::cancel(std::path::Path::new(orchard_runtime::usbmux::SOCKET), &cache, &ecid, Duration::from_secs(90)));
    Ok((There { jobs, heard, log, cancel }, device))
}

fn worker_gone() -> Error {
    Error::new(Code::Io, "the split's worker stopped")
}

/// The storage read, the size asked for and made, and the restart into
/// `os`.
pub(super) fn split(there: &There, wanted: &Wanted, ui: &Ui, os: &str) -> Result<Ended> {
    use orchard_flow::Event;
    use orchard_runtime::companion::Job;
    let There { jobs, heard, log, cancel } = there;
    let named = orchard_flow::for_device;
    let say = |text: &str| ui.say(text);
    let send = |job: Job| jobs.send(job).map_err(|_| worker_gone());
    let restart = |why: Error| -> Error {
        let (done, answered) = std::sync::mpsc::channel();
        // Time for the worker to save the program's log first.
        std::thread::sleep(Duration::from_secs(3));
        let _ = jobs.send(Job::Restart(done));
        let _ = answered.recv_timeout(Duration::from_secs(20));
        why.hint(format!("{}; the ramdisk's log is {}", named("your iPad restarts into iPadOS"), log.display()))
    };
    let mut asked = false;
    // The size approved for iOS, while its snapshot is removed first.
    let mut approved: Option<u64> = None;
    let mut removed = false;
    // What goes, and the size before and after, for the last line.
    let mut gone: Vec<String> = Vec::new();
    let mut before: Option<u64> = None;
    let mut after = 0;
    // The smallest size was approved, whatever it turns out to be.
    let mut smallest = false;
    let mut resize_started = Instant::now();
    let mut warned = false;
    let mut resizing = String::new();
    // Whether anything was done: not where the storage is so already.
    let mut changed = true;
    let mut last = 0u64;
    let until = Instant::now() + Duration::from_secs(3600);
    loop {
        // Ctrl-C while the storage is resized: once is a slip.
        match INTERRUPTS.load(std::sync::atomic::Ordering::SeqCst) {
            0 => {}
            1 if !warned => {
                warned = true;
                ui.warn(named("Press Ctrl-C again to cancel: iPadOS is put back as it was"));
            }
            1 => {}
            // The second press cancels: APFS gives the shrink up and puts
            // the container back, and the device restarts into iOS.
            _ => {
                ui.now("Cancelling");
                return match cancel() {
                    Ok(true) => Err(Error::new(Code::Refused, named("the resize was cancelled: iPadOS is as it was, and your iPad restarts"))),
                    Ok(false) => Err(Error::new(Code::NoDevice, named("your iPad wasn't found to cancel the resize: it goes on by itself")).hint("run orchard resize --ramdisk again to see how it ends")),
                    Err(e) => Err(e.context(named("the resize couldn't be cancelled and goes on on your iPad"))),
                };
            }
        }
        let event = match heard.recv_timeout(Duration::from_secs(1)) {
            Ok(event) => event,
            Err(_) if Instant::now() > until => return Err(restart(Error::new(Code::Timeout, "the split did not end within an hour"))),
            Err(_) => continue,
        };
        match event {
            Event::IpadosReady { layout } if !asked => {
                let mut disk = storage(&layout, os);
                if let Some((name, space)) = &wanted.adds {
                    disk.adds = Some(Adds { name: (*name).to_owned(), needs: space.minimum_gb(), recommends: space.recommended_gb(), gets: orchard_flow::suggested_size(&layout, space) });
                    if !disk.has_room() {
                        if let Some(named) = wanted.erases.and_then(|asks| asks(&layout)) {
                            let (done, answered) = std::sync::mpsc::channel();
                            send(Job::Restart(done))?;
                            let _ = answered.recv_timeout(Duration::from_secs(20));
                            return Ok(Ended::Erase(named));
                        }
                        let spare = disk.total.saturating_sub(disk.least(disk.removable));
                        return Err(restart(Error::new(Code::Refused, format!("{name} needs {} GB, and {os} can spare {} GB", space.minimum_gb(), in_gb(spare))).hint(named("Delete some apps or files on your iPad, then install again."))));
                    }
                }
                before.get_or_insert(disk.now);
                let kept = layout.bytes().floor;
                say(&format!("Storage {} GB. {os} has {} GB and needs at least {} GB: up to {} GB can be freed.", in_gb(disk.total), in_gb(disk.now), in_gb(kept), in_gb(disk.total.saturating_sub(disk.least(false)))));
                // The snapshot's space is known once it is gone: the size
                // approved before holds where it fits, else it is asked again.
                // The smallest size is the device's own word once it is gone.
                let held = approved.take().map(|bytes| match disk.least(false) {
                    least if smallest && least.abs_diff(bytes) <= GB => least,
                    _ => bytes,
                });
                removed |= held.is_some();
                if let (Some(_), true) = (held.filter(|bytes| *bytes < disk.least(false)), ui.asks()) {
                    ui.warn(&format!("{os} needs {} GB without its snapshot too: choose its size again.", in_gb(disk.least(false))));
                }
                let approves = |removing: bool| (wanted.erase_linux || disk.parts.is_empty()) && (wanted.remove_snapshot || !removing);
                // What a resize takes away is approved first, once for all
                // of it; the flags approve it for scripts.
                let known = |going: &[String]| going.iter().all(|thing| gone.contains(thing));
                let choose = |from: Option<Marked>| ui.storage(&disk, from, |going| known(going));
                let (mut bytes, mut removing) = match (held.filter(|bytes| *bytes >= disk.least(false) || !ui.asks()), wanted.size) {
                    (Some(bytes), _) => (bytes, false),
                    (None, Some(free)) => {
                        let most = (disk.total.saturating_sub(if wanted.remove_snapshot { 0 } else { kept }) / GB) as u32;
                        if free > most {
                            return Err(restart(Error::new(Code::InvalidInput, format!("{free} GB is not between 0 and {most}: nothing was changed"))));
                        }
                        (disk.total.saturating_sub(u64::from(free) * GB), wanted.remove_snapshot && disk.snapshot && disk.removable)
                    }
                    (None, None) if ui.asks() => match choose(None) {
                        Some(at) => (at.size.bytes, at.removing),
                        None => return Err(restart(left())),
                    },
                    (None, None) => return Err(restart(Error::new(Code::InvalidInput, format!("give the GB to free after {os} with --size: nothing was changed")))),
                };
                // Asked on the storage screen already, but for a size given
                // with --size.
                let asked_there = ui.asks() && wanted.size.is_none();
                if !asked_there && !known(&disk.erased(removing)) && !approves(removing) && !ui.erases(&disk.erased(removing)) {
                    if !ui.asks() {
                        return Err(restart(Error::new(Code::Refused, format!("{} would be erased: nothing was changed", disk.erased(removing).join(", "))).hint("--erase-linux allows it")));
                    }
                    let Some(at) = choose(Some(Marked { size: Chosen { bytes, ..Default::default() }, removing })) else { return Err(restart(left())) };
                    (bytes, removing) = (at.size.bytes, at.removing);
                }
                let going = disk.erased(removing);
                gone = if gone.is_empty() { going } else { gone };
                if removing {
                    let Some(snapshot) = &layout.snapshot else { continue };
                    approved = Some(bytes);
                    smallest = bytes == disk.least(true);
                    ui.now("Removing the snapshot");
                    send(Job::RemoveSnapshot { name: snapshot.name.clone() })?;
                    continue;
                }
                if bytes < kept {
                    return Err(restart(Error::new(Code::InvalidInput, format!("{os} needs at least {} GB: its size was not changed", in_gb(kept)))));
                }
                asked = true;
                after = bytes;
                resizing = format!("Resizing {os}");
                ui.now(&resizing);
                resize_started = Instant::now();
                send(Job::Resize { ipados: bytes })?;
                guard_interrupt();
                last = 0;
                let _ = last;
            }
            Event::SplitProgress(p) if p.measured_bytes != last => {
                last = p.measured_bytes;
                say(named(&format!("iPadOS is {:.2} GB, going to {:.2} GB", p.measured_bytes as f64 / 1e9, p.target_bytes as f64 / 1e9)));
                // A larger container is there at once: nothing to count. A
                // smaller one can stay at 0% for a while.
                if p.percent() > 0 || before.is_some_and(|before| after < before) {
                    ui.percent(&resizing, p.percent());
                }
            }
            // A split an earlier run started is still going: watched from here on.
            Event::SplitRunning { .. } if !asked => {
                asked = true;
                resizing = format!("Resizing {os}");
                ui.now(&resizing);
                guard_interrupt();
            }
            Event::SnapshotRefused(why) => return Err(restart(Error::new(Code::Refused, format!("{}: {why}", named("your iPad didn't remove the snapshot"))))),
            Event::SplitRefused(why) => return Err(restart(Error::new(Code::Refused, why))),
            Event::SplitUnchanged => changed = false,
            Event::SplitFinished { ok: false } => return Err(restart(Error::new(Code::Refused, "the split stopped"))),
            Event::SplitFinished { ok: true } => break,
            _ => {}
        }
    }
    let took = spoken(resize_started.elapsed());
    let erased = gone.join(" and ");
    ui.done(&match before {
        Some(before) if before != after => format!("Resized {os} from {} GB to {} GB in {took}", in_gb(before), in_gb(after)),
        // Its size stays: what went is what was done.
        Some(_) if !erased.is_empty() && (changed || removed) => format!("Erased {erased}"),
        Some(_) => format!("{os} has {} GB already", in_gb(after)),
        // An earlier run's, watched to its end.
        None => format!("Resized {os}"),
    });
    let (done, answered) = std::sync::mpsc::channel();
    send(Job::Restart(done))?;
    let _ = answered.recv_timeout(Duration::from_secs(20));
    Ok(Ended::Split(changed))
}

/// The resize with a scripted ramdisk, for the install's demo: the same
/// screen and the same loop, and nothing on any device.
pub(super) fn pretend(ui: &Ui, wanted: &Wanted, os: &str) -> Result<Ended> {
    use orchard_flow::Event;
    use orchard_runtime::companion::Job;
    let (jobs, asked) = std::sync::mpsc::channel();
    let (events, heard) = std::sync::mpsc::channel();
    ui.now("Starting the ramdisk");
    std::thread::sleep(Duration::from_secs(3));
    ui.now("Reading the storage");
    std::thread::spawn(move || {
        let (total, now, gb) = (128u32, 128u32, 1_000_000_000u64);
        std::thread::sleep(Duration::from_secs(1));
        let layout = orchard_flow::Layout { total_gb: total, ipados_gb: now, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
        let _ = events.send(Event::IpadosReady { layout });
        while let Ok(job) = asked.recv() {
            match job {
                Job::Resize { ipados } => {
                    let (before, target) = (u64::from(now) * gb, ipados);
                    for step in 0..=50u64 {
                        let measured = before - (before - target) * step / 50;
                        let _ = events.send(Event::SplitProgress(orchard_flow::SplitProgress { before_bytes: before, target_bytes: target, measured_bytes: measured, step_target_bytes: None, confirmed_at: None, started_at: None }));
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    // The install finds the room that was made.
                    std::env::set_var("ORCHARD_DEMO_ENV", "fresh");
                    std::env::set_var("ORCHARD_DEMO_ROOM", ((u64::from(total) * gb - target) / gb).to_string());
                    let _ = events.send(Event::SplitFinished { ok: true });
                }
                Job::Restart(done) => drop(done.send(true)),
                _ => {}
            }
        }
    });
    let there = There { jobs, heard, log: std::path::PathBuf::new(), cancel: Box::new(|| Ok(true)) };
    split(&there, wanted, ui, os)
}

/// Ctrl-C presses since [`guard_interrupt`]: the split's loop reads them.
pub(super) static INTERRUPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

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

/// How long a device is waited for where --wait doesn't say.
const WAIT: u64 = 600;

/// The one device on USB that runs iOS or waits in recovery mode, of those
/// the device flags leave.
fn to_enter(global: &Global) -> Result<Option<orchard_usb::Device>> {
    let listed = orchard_usb::list().map_err(orchard_device::usb::error)?;
    let selector = global.selector(None);
    let fit: Vec<&orchard_usb::Device> = listed.iter().filter(|d| matches!(d.mode, Mode::Normal | Mode::Recovery) && selector.matches(d)).collect();
    match selector.choose(&fit)? {
        orchard_device::select::Choice::One(i) => Ok(Some(fit[i].clone())),
        orchard_device::select::Choice::Nothing => Ok(None),
        orchard_device::select::Choice::Several(n) => Err(Error::new(Code::Ambiguous, format!("{n} devices match")).hint(orchard_device::select::NAME_ONE)),
    }
}

/// The device in DFU mode (with `pongo`, or in Pongo), taken there first by
/// the guided steps of `orchard dfu enter` where it is on USB otherwise and
/// a person is at the terminal. The guide is kept to that one device:
/// another one connected (a tablet running Linux) is left alone.
fn into_dfu(global: &Global, wait: u64, pongo: bool, say: &dyn Fn(&str)) -> Result<orchard_usb::Device> {
    let there = super::run::find_in(global, Duration::ZERO, pongo);
    if !there.as_ref().is_err_and(|e| e.code == Code::NoDevice) {
        return there;
    }
    let mut wait = wait;
    if let Some(device) = to_enter(global)? {
        let mut only = global.clone();
        only.device.location = Some(device.location);
        super::run::guide_first(&only, wait, false)?;
        wait = if wait == 0 { WAIT } else { wait };
    }
    if super::run::find_in(global, Duration::ZERO, pongo).is_err() {
        say("Put it into DFU mode now");
    }
    super::run::find_in(global, Duration::from_secs(wait), pongo)
}

/// Apple's restore system for the device into the cache: downloaded once.
fn fetch(global: &Global, catalog: &Catalog, device: &orchard_flow::Device, ui: &Ui) -> Result<()> {
    let restore = orchard_runtime::ramdisk_access::firmware(catalog, device)?;
    let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
    let say = |text: &str| ui.say(text);
    let mut lines = orchard_boards::ramdisk::download_lines(format!("Apple's restore system for iOS {}", restore.version), &say);
    let mut heard = |done: u64, total: u64| {
        lines(done, total);
        ui.percent("Downloading", (done * 100).checked_div(total).unwrap_or(100) as u32);
    };
    orchard_boards::ramdisk::fetch_url_heard(&store, &catalog.board(&device.board)?, &restore.url, &mut heard).map(drop)
}

/// The storage as the person sees and changes it.
pub(super) fn storage(layout: &orchard_flow::Layout, os: &str) -> Storage {
    let held = layout.snapshot.as_ref().and_then(|s| s.frees_gb);
    let exact = layout.bytes();
    Storage {
        total: exact.total,
        os: os.to_owned(),
        now: exact.ipados,
        used: exact.used.saturating_sub(u64::from(held.unwrap_or(0)) * GB),
        floor: exact.floor,
        snapshot: layout.snapshot.is_some(),
        held,
        removable: matches!(layout.snapshot_offer(), Some((_, orchard_flow::SnapshotOffer::Remove))),
        parts: layout.outside.iter().map(|p| (p.name.clone(), p.gb)).collect(),
        stays: layout.stays.iter().map(|(name, bytes)| (name.to_lowercase(), format!("{:.1}", *bytes as f64 / 1e9))).collect(),
        adds: None,
        whole: false,
    }
}

/// The device in DFU mode (or in Pongo): guided there where a person is at
/// the terminal, waited for in a script.
pub(super) fn reach_dfu(global: &Global, wait: u64, ui: &Ui) -> Result<orchard_usb::Device> {
    let there = super::run::find_in(global, Duration::ZERO, true);
    if !there.as_ref().is_err_and(|e| e.code == Code::NoDevice) {
        if there.is_ok() && ui.asks() {
            ui.say_restore();
        }
        return there;
    }
    if ui.asks() {
        super::dfu_steps::reach(ui, global)?;
        return super::run::find_in(global, Duration::from_secs(20), true);
    }
    ui.say("Put it into DFU mode now");
    super::run::find_in(global, Duration::from_secs(wait), true)
}

/// Ctrl-C ends the run at once, with the terminal as it was before.
pub(super) fn end_on_interrupt() {
    extern "C" fn end(_signal: libc::c_int) {
        const SAID: &[u8] = b"\x1b[0m\x1b[?25h\n  Stopped by Ctrl-C.\n";
        super::term::restore_on_signal();
        let to = match super::term::TTY_FD.load(std::sync::atomic::Ordering::SeqCst) {
            fd if fd >= 0 => fd,
            _ => 2,
        };
        // SAFETY: write and _exit are async-signal-safe.
        unsafe {
            libc::write(to, SAID.as_ptr().cast(), SAID.len());
            libc::_exit(130);
        }
    }
    // SAFETY: a handler of async-signal-safe calls only.
    unsafe {
        libc::signal(libc::SIGINT, end as *const () as libc::sighandler_t);
    }
}

extern "C" fn on_interrupt(_signal: libc::c_int) {
    INTERRUPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// From here on Ctrl-C does not end the run at once: while the storage is
/// resized, the first one is answered with what is going on, and only a
/// second one quits (the device finishes the resize by itself either way).
pub(super) fn guard_interrupt() {
    INTERRUPTS.store(0, std::sync::atomic::Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t);
    }
}

#[cfg(test)]
mod route_choice_tests {
    use super::{route_choices, route_names};
    use orchard_flow::{Access, Device, DeviceId, Helper, Model, OsVersion, Routes, Sequence, Start, Support, Version};
    /// The demo's device knows the jobs the resize sends: it stood at
    /// "Resizing" for good when one was new to it.
    #[test]
    fn the_demo_resizes_to_the_end() {
        let ui = super::Ui::start("orchard install", true);
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let wanted = super::Wanted { files: None, pongo: None, wait: 0, timeout: 0, size: Some(64), erase_linux: false, remove_snapshot: false, adds: None, erases: None };
            done.send(super::pretend(&ui, &wanted, "iPadOS").is_ok())
        });
        assert!(ended.recv_timeout(std::time::Duration::from_secs(40)).expect("it stands still"));
    }


    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn a_route_says_which_ios_it_is_for() {
        assert_eq!(super::works_on(&[(v("15.0"), None)]).as_deref(), Some("iOS 15 or later"));
        assert_eq!(super::works_on(&[(v("12.0"), Some(v("14.8.1")))]).as_deref(), Some("iOS 12 to 14"));
        assert_eq!(super::works_on(&[(v("12.0"), Some(v("12.5.8"))), (v("14.0"), None)]).as_deref(), Some("iOS 12 or later"));
        assert_eq!(super::works_on(&[]), None);
    }

    /// The access routes as routes.toml gives them to a chip that has them
    /// all but the ramdisk, which `ramdisk` adds first.
    fn device(os: &str, a11: bool, ramdisk: bool) -> Device {
        let mut access = vec![
            Access { named: false, helper: Helper::Palera1n, versions: vec![(v("15.0"), None)] },
            Access { named: false, helper: Helper::Amethyst, versions: vec![(v("12.0"), Some(v("13.7")))] },
            Access { named: false, helper: Helper::Checkra1n, versions: vec![(v("12.0"), Some(v("14.8.1")))] },
            Access { named: false, helper: Helper::Dopamine, versions: vec![(v("15.0"), Some(v("18.7.1")))] },
        ];
        if ramdisk {
            access.insert(0, Access { named: false, helper: Helper::Ramdisk, versions: vec![(v("12.0"), None)] });
        }
        Device { id: DeviceId("e".into()), board: "x".into(), name: "X".into(), model: Model::IphoneHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Exact(v(os)), routes: Routes { access, boot: vec![Start::Ibss], kdfu: false }, arm: false, a11, passcode: None, whole_device: false }
    }

    fn names(device: &Device) -> Vec<&'static str> {
        route_choices(device).into_iter().map(|h| route_names(h).1).collect()
    }

    #[test]
    fn the_ramdisk_route_is_recommended_before_the_a11() {
        assert_eq!(names(&device("17.7.11", false, true)), ["ramdisk", "palera1n", "dopamine"]);
        assert_eq!(names(&device("12.5.8", false, true)), ["ramdisk", "amethyst", "checkra1n"]);
        // Wherever the data puts it.
        let mut last = device("15.3.1", false, true);
        last.routes.access.rotate_left(1);
        assert_eq!(names(&last), ["ramdisk", "palera1n", "dopamine"]);
        // Board data from before: the routes it has, its default first.
        assert_eq!(names(&device("17.7.11", false, false)), ["palera1n", "dopamine"]);
    }

    #[test]
    fn on_the_a11_dopamine_goes_first_and_the_ramdisk_route_is_offered_last() {
        assert_eq!(names(&device("16.7.16", true, false)), ["dopamine", "palera1n", "ramdisk"]);
        // Where Dopamine doesn't take the version.
        assert_eq!(names(&device("26.2", true, false)), ["palera1n", "ramdisk"]);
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
