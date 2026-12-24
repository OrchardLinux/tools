//! `resize`: gets Resize APFS, the app that resizes iPadOS, onto the device
//! and running, by an access route. The person does the rest in the app.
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
    /// ramdisk: the GB for Linux after iOS; asked for where not given
    #[arg(long, value_name = "GB")]
    size: Option<u32>,
    /// ramdisk: the partitions after iOS (an installed Linux) may be erased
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
    /// --ramdisk: the installed iOS's build (such as 21H461), where it is
    /// known and the device can't be asked: saves reading it from the ramdisk
    #[arg(long, hide = true, value_name = "BUILD")]
    ios_build: Option<String>,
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
    let say = |message: &str| {
        output::progress(global, &format!("[{:.3}s] {message}", started.elapsed().as_secs_f64()));
        orchard_cache::runlog::shown("shown", message);
    };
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
    // No route named: the connected device's own, asked for where several fit.
    let route = match named {
        Some(route) => route,
        None => choose_route(&catalog, &global.selector(None), &say)?,
    };
    if route == "ramdisk" {
        return ramdisk(global, args, &catalog, &say, started);
    }
    // What only the ramdisk route takes.
    if args.size.is_some() || args.erase_linux || args.ramdisk_files.is_some() || args.ios_build.is_some() || args.pongo.is_some() {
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
    // No device in DFU mode yet and one runs iOS: the ramdisk route's own
    // step. Enter restarts it into recovery mode, from where DFU mode is
    // entered; DFU mode by hand right away is taken as well. The restart
    // follows a key press, never by itself.
    let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
    let running = match listed.iter().any(|d| d.mode == Mode::Dfu) {
        true => None,
        false => orchard_runtime::usbmux::devices(socket).ok().and_then(|all| all.into_iter().find(|d| d.usb)).map(|d| d.udid),
    };
    let mut recovery = None;
    let wait = match (running, args.wait) {
        (Some(udid), 0) if std::io::stdin().is_terminal() => {
            say("Press Enter to restart it into recovery mode, then put it into DFU mode from there. Or put it into DFU mode now");
            recovery = Some(enter_recovery_on_enter(udid, socket.to_owned()));
            600
        }
        (Some(_), 0) => {
            say("Put it into DFU mode now");
            600
        }
        (_, wait) => wait,
    };
    let found = super::run::find(global, Duration::from_secs(wait));
    if let Some((stop, waiting)) = recovery.take() {
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = waiting.join();
    }
    let found = found?;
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
        a11_passcode_question(None)?;
    }
    say(&format!("{} at {}", seen.device.name, session.device().location));
    // From here on the lines name the device's own system (iOS on an iPhone).
    orchard_flow::set_device_model(seen.device.model);

    if let Some(overlay) = &overlay {
        say(orchard_flow::for_device("Starting iPadOS with Resize APFS"));
        orchard_runtime::chain::boot_ipados_with(&executor, &mut session, overlay)?;
        session.wait_for(Mode::Normal, Duration::from_secs(args.timeout))?;
        return Ok(Started { board: board.name, route: route.to_owned(), version: app.version, seconds: started.elapsed().as_secs_f64(), removed: false }.into());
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
    Ok(Started { board: board.name, route: route.to_owned(), version: app.version, seconds: started.elapsed().as_secs_f64(), removed: true }.into())
}

/// The device a resize with no route named works on, as far as it tells:
/// one running iOS (with its version and whether a passcode is set), or in
/// DFU or recovery mode (its iOS is not known). Where several are
/// connected, the one the device flags name or the person chooses
/// (`Selector::choose`, as every command does); None with none connected.
fn connected(catalog: &Catalog, selector: &Selector) -> Result<Option<orchard_flow::Device>> {
    use orchard_device::select::Choice;
    let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
    let running: Vec<String> = orchard_runtime::usbmux::devices(socket).unwrap_or_default().into_iter().filter(|d| d.usb).map(|d| d.udid).collect();
    let runs_ios = |d: &orchard_usb::Device| d.mode == Mode::Normal && d.identity.udid.as_ref().is_some_and(|u| running.iter().any(|v| v.eq_ignore_ascii_case(u)));
    let listed = orchard_usb::list().unwrap_or_default();
    let candidates: Vec<&orchard_usb::Device> = listed.iter().filter(|d| (runs_ios(d) || matches!(d.mode, Mode::Dfu | Mode::Recovery)) && selector.matches(d)).collect();
    let usb = match selector.choose(&candidates)? {
        Choice::One(i) => candidates[i],
        Choice::Nothing => return Ok(None),
        Choice::Several(n) => return Err(Error::new(Code::Ambiguous, format!("{n} iPhones or iPads are connected")).hint(orchard_device::select::NAME_ONE)),
    };
    if !runs_ios(usb) {
        return Ok(orchard_runtime::identify(catalog, usb).map(|seen| seen.device).filter(|device| !device.board.is_empty()));
    }
    let udid = usb.identity.udid.as_deref().unwrap_or_default();
    let Ok(told) = orchard_runtime::lockdown::ask(socket, udid) else { return Ok(None) };
    let Some(board) = told.product.as_deref().and_then(|product| catalog.board_for_product(product).ok()) else { return Ok(None) };
    let mut device = orchard_runtime::describe(catalog, &board, told.ecid.as_deref().unwrap_or_default());
    if let Some(version) = told.version.as_deref().and_then(orchard_flow::Version::parse) {
        device.os = orchard_flow::OsVersion::Exact(version);
    }
    device.passcode = told.password_protected;
    Ok(Some(device))
}

/// A route's name in the question, and what `--access` takes.
fn route_names(helper: orchard_flow::Helper) -> (&'static str, &'static str) {
    use orchard_flow::Helper;
    match helper {
        Helper::Ramdisk => ("Ramdisk", "ramdisk"),
        Helper::Palera1n => ("palera1n", "palera1n"),
        Helper::Checkra1n => ("checkra1n", "checkra1n"),
        Helper::Dopamine => ("Dopamine", "dopamine"),
        Helper::Amethyst => ("Amethyst", "amethyst"),
    }
}

/// The routes that can resize `device`, the one taken by default first
/// (the installer's own rule, `rules::default_helper`), the others in the
/// data's order. On the A11 the ramdisk route is among them though the data
/// doesn't list it there: it asks about the passcode before it starts.
fn route_choices(device: &orchard_flow::Device) -> Vec<orchard_flow::Helper> {
    use orchard_flow::rules::{self, Fit};
    use orchard_flow::Helper;
    let mut fitting: Vec<Helper> = device.routes.access.iter().map(|a| a.helper).filter(|h| rules::helper_fit(device, *h) != Fit::No).collect();
    if device.a11 && !fitting.contains(&Helper::Ramdisk) {
        fitting.push(Helper::Ramdisk);
    }
    if let Some(default) = rules::default_helper(device).filter(|d| fitting.contains(d)) {
        fitting.retain(|h| *h != default);
        fitting.insert(0, default);
    }
    fitting
}

/// The access route for a resize that names none: the connected device's
/// default, or in a terminal the one chosen among those that fit it.
fn choose_route(catalog: &Catalog, selector: &Selector, say: &dyn Fn(&str)) -> Result<&'static str> {
    let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
    // A ramdisk of ours still running from an earlier run: that run goes on.
    if orchard_runtime::usbmux::devices(socket).unwrap_or_default().iter().any(|d| d.usb && orchard_runtime::ramdisk_access::status(socket, &d.udid).is_ok()) {
        return Ok("ramdisk");
    }
    let device = connected(catalog, selector)?.ok_or_else(|| {
        Error::new(Code::NotFound, "no iPhone or iPad is connected").hint("connect it by USB, running iOS or in DFU mode, and run this again")
    })?;
    orchard_flow::set_device_model(device.model);
    let choices = route_choices(&device);
    let Some(first) = choices.first() else {
        return Err(Error::new(Code::Unsupported, format!("nothing resizes this {} with the iOS it runs", device.name)));
    };
    if choices.len() == 1 || !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        say(&format!("{}: access by {}", device.name, route_names(*first).0));
        return Ok(route_names(*first).1);
    }
    use super::term::{s, Term, FG, MUTED, TITLE};
    let mut term = Term::new(None);
    term.line(vec![s(format!("How should Resize APFS get access to this {}?", device.name), TITLE)]);
    let rows: Vec<Vec<super::term::Span>> = choices
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let mut row = vec![s(route_names(*h).0, FG)];
            if i == 0 {
                row.push(s(" (recommended)", MUTED));
            }
            row
        })
        .collect();
    match term.pick(&rows, 0, "↑ ↓ choose · Enter continue · Esc leave") {
        Some(index) => {
            orchard_cache::runlog::shown("shown", &format!("{}: access by {}", device.name, route_names(choices[index]).0));
            Ok(route_names(choices[index]).1)
        }
        None => Err(Error::new(Code::Refused, "nothing was changed")),
    }
}

#[derive(Serialize)]
struct Started {
    board: String,
    route: String,
    version: String,
    seconds: f64,
    /// The checkra1n session is over and the app is off the device again.
    removed: bool,
}

impl Report for Started {
    fn human(&self) -> Vec<u8> {
        if self.removed {
            return format!("Resize APFS {} is off {} again ({}).\n", self.version, self.board, self.route).into_bytes();
        }
        // The ramdisk route puts no app on the device.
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

/// `resize --ramdisk`: starts Apple's restore ramdisk with our program and
/// runs the installer's split on it (the companion worker, as the installers
/// drive it), then restarts the device into iOS.
fn ramdisk(global: &Global, args: &Args, catalog: &Catalog, say: &dyn Fn(&str), started: Instant) -> Result<Output> {
    use orchard_flow::Event;
    use orchard_runtime::companion::{self, Job};
    // The run log: this command's lines, the start's steps and what USB
    // shows meanwhile. stderr stays the terminal's, for the size's bar.
    if orchard_cache::runlog::start("resize", &super::run_title()).is_some() {
        orchard_runtime::session_log::computer();
    }
    let files = args.ramdisk_files.as_deref();
    let socket = std::path::Path::new(orchard_runtime::usbmux::SOCKET);
    let (quiet, _log) = std::sync::mpsc::channel();
    let mut options = Options::new(orchard_flow::App::Installer);
    options.data = Some(global.data_dir()?);
    if let Some(cache) = &global.cache {
        options.cache = cache.clone();
    }
    if args.pongo.is_some() {
        options.pongo = args.pongo.clone();
    }
    let executor = options.executor(quiet)?;
    // A ramdisk of ours still running, from a run that ended or lost its
    // terminal: it says who it is without the boot's token, and with the
    // token kept for the device this run goes on there, without a new start.
    let still = orchard_runtime::usbmux::devices(socket)
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.usb)
        .find_map(|d| orchard_runtime::ramdisk_access::status(socket, &d.udid).ok().map(|s| (d.udid, s)));
    let (udid, token, device) = match still {
        Some((udid, status)) => {
            let board = catalog.board_for_product(&status.machine)?;
            let device = orchard_runtime::describe(catalog, &board, &status.ecid);
            let working = status.operation.as_deref() == Some("running");
            match orchard_runtime::ramdisk_access::saved_token(executor.cache(), &status.ecid) {
                Some(token) => {
                    say(&format!("{} is still in Apple's restore system from an earlier run{}: going on there", device.name, if working { ", resizing" } else { "" }));
                    (udid, token, device)
                }
                // Another computer started it: nothing there can be changed from here.
                None if working => {
                    return Err(Error::new(Code::Locked, format!("{} is in Apple's restore system, resizing, started from another computer", device.name)).hint("leave it connected; it can be restarted into iOS when the resize is over"));
                }
                None => {
                    orchard_runtime::ramdisk_access::restart(socket, &udid)?;
                    return Err(Error::new(Code::Refused, format!("{} was in Apple's restore system from a run this computer has no key for: it restarts into iOS now", device.name)).hint("run the command again when iOS is up"));
                }
            }
        }
        None => {
        // The restore ramdisk has to be the installed iOS's own: the device says
        // which that is while iOS runs, not in DFU mode.
        let running = orchard_runtime::usbmux::devices(socket)
            .ok()
            .and_then(|all| all.into_iter().find(|d| d.usb))
            .and_then(|d| orchard_runtime::lockdown::ask(socket, &d.udid).ok().map(|a| (d.udid, a)))
            .filter(|(_, a)| a.product.is_some() && (a.build.is_some() || a.version.is_some()));
        let running_udid = running.as_ref().map(|(udid, _)| udid.clone());
        let running = running.map(|(_, a)| a);
        // Enter restarts the device into recovery mode; a device put into
        // DFU mode by hand meanwhile ends the wait for Enter.
        let mut recovery: Option<(std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>)> = None;
        // The A11's question is asked once, as early as the chip is known.
        let mut a11_asked = false;
        if let Some(a) = &running {
            say(&format!("{} runs iOS {} ({})", a.product.as_deref().unwrap_or_default(), a.version.as_deref().unwrap_or("?"), a.build.as_deref().unwrap_or("build not told")));
            let a11 = a.product.as_deref().and_then(|p| catalog.board_for_product(p).ok()).and_then(|board| catalog.board_chip(&board).ok()).is_some_and(|chip| chip.soc == "t8015");
            if a11 {
                a11_passcode_question(a.password_protected)?;
                orchard_runtime::ramdisk_access::confirm_a11();
                a11_asked = true;
            }
            // Its download runs while iOS is still up, before the device is asked for.
            let early = a.product.as_deref().and_then(|p| catalog.board_for_product(p).ok()).and_then(|board| {
                let found = orchard_runtime::restore_firmware::find(a.product.as_deref()?, a.build.as_deref(), a.version.as_deref()).ok()?;
                say(&format!("Fetching Apple's restore ramdisk and kernel of iOS {} ({})", found.version, found.build));
                let store = orchard_cache::store::Store::open(global.cache.as_deref()).ok()?;
                Some(orchard_boards::ramdisk::fetch_url(&store, &board, &found.url).map(drop))
            });
            if let Some(Err(e)) = early {
                return Err(e);
            }
            // DFU mode is entered from recovery mode: entered by hand from
            // iOS, the start is lost more often (an iPhone 8 restarted into
            // iOS right after the first stage, 6 of 6 times, and started
            // from recovery mode, 2026-12-21). The restart follows a key
            // press, never by itself, and DFU mode by hand stays possible.
            match running_udid.clone().filter(|_| std::io::stdin().is_terminal()) {
                Some(udid) => {
                    say("Press Enter to restart it into recovery mode, then put it into DFU mode from there. Or put it into DFU mode now");
                    recovery = Some(enter_recovery_on_enter(udid, socket.to_owned()));
                }
                None => say("Put it into DFU mode now"),
            }
        } else if args.ios_build.is_none() {
            // Not seen running iOS, or it does not answer there: our program
            // reads which iOS it has, in Apple's restore ramdisk.
            say("No device tells which iOS it has: that is read once it is started from DFU mode");
            say("Put it into DFU mode now");
        }
        let wait = if (running.is_some() || args.ios_build.is_none()) && args.wait == 0 { 600 } else { args.wait };
        // A device that already runs Pongo (put there by another loader) is
        // taken as it is: the ramdisk starts from that Pongo.
        let found = super::run::find_in(global, Duration::from_secs(wait), true);
        if let Some((stop, waiting)) = recovery.take() {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = waiting.join();
        }
        let found = found?;
        if let (Some(asked), Some(dfu)) = (running.as_ref().and_then(|a| a.ecid.as_deref()), found.identity.ecid.as_deref()) {
            if orchard_runtime::ecid_key(asked) != orchard_runtime::ecid_key(dfu) {
                return Err(Error::new(Code::DeviceChanged, "the device in DFU mode is not the one that ran iOS"));
            }
        }
        let seen = orchard_runtime::identify(catalog, &found)
            .filter(|seen| !seen.device.board.is_empty())
            .ok_or_else(|| Error::new(Code::Unsupported, "the device in DFU mode is no board the data knows"))?;
        say(&format!("{} ({})", seen.device.name, seen.device.board));
        let a11 = catalog.board(&seen.device.board).and_then(|board| catalog.board_chip(&board)).is_ok_and(|chip| chip.soc == "t8015");
        if a11 && !a11_asked {
            a11_passcode_question(None)?;
            orchard_runtime::ramdisk_access::confirm_a11();
        }
        // The log takes the board into its name here: said once it has it.
        orchard_cache::runlog::device(&seen.device.board, &format!("{}, {:?} at {}", seen.device.board, found.mode, found.location));
        if let Some(log) = orchard_cache::runlog::path() {
            say(&format!("Log: {}", log.display()));
        }
        let mut installed = running.as_ref().map(orchard_runtime::ramdisk_access::Installed::from).unwrap_or_default();
        if args.ios_build.is_some() {
            installed.build = args.ios_build.clone();
        }
        let ramdisk = orchard_runtime::ramdisk_access::start(&executor, &seen.device, &installed, files, Duration::from_secs(args.timeout), say)?;
        let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
        // orchard ramdisk-shell finds this boot's token there.
        std::fs::write(super::ramdisk_shell::token_file(&store), &ramdisk.token)?;
        (ramdisk.udid, ramdisk.token, seen.device.clone())
        }
    };
    let board = catalog.board(&device.board)?;
    let store = orchard_cache::store::Store::open(global.cache.as_deref())?;
    // From here on the lines name the device as it is: an iPad with iPadOS,
    // an iPhone or iPod touch with iOS, an Apple TV with tvOS. They are
    // written for an iPad (orchard_flow::for_device).
    orchard_flow::set_device_model(device.model);
    let named = orchard_flow::for_device;

    let (events, heard) = std::sync::mpsc::channel();
    let logs = store.dir().join("logs");
    let jobs = companion::spawn(events, logs.clone());
    let send = |job: Job| jobs.send(job).map_err(|_| Error::new(Code::Io, "the split's worker stopped"));
    send(Job::Attach { udid: udid.clone(), device: device.clone(), token, port: orchard_boards::ramdisk::PROBE_PORT })?;
    let log = companion::log_file(&logs, &device.board, &udid);
    let restart = |why: Error| -> Error {
        let (done, answered) = std::sync::mpsc::channel();
        // Time for the worker to save the program's log first.
        std::thread::sleep(Duration::from_secs(3));
        let _ = jobs.send(Job::Restart(done));
        let _ = answered.recv_timeout(Duration::from_secs(20));
        why.hint(format!("{}; the ramdisk's log is {}", named("your iPad restarts into iPadOS"), log.display()))
    };
    let mut asked = false;
    // The system snapshot: its removal was offered, and is under way.
    let mut snapshot_offered = false;
    let mut removing = false;
    let mut warned = false;
    let mut last = 0u64;
    let until = Instant::now() + Duration::from_secs(3600);
    let gb = loop {
        // Ctrl-C while the storage is resized: once is a slip.
        match INTERRUPTS.load(std::sync::atomic::Ordering::SeqCst) {
            0 => {}
            1 if !warned => {
                warned = true;
                eprintln!();
                say(named("iPadOS is being resized. Press Ctrl-C again to cancel the resize and end orchard resize: iPadOS is put back as it was, and your iPad restarts."));
            }
            1 => {}
            // The second press cancels: APFS gives the shrink up and puts
            // the container back, and the device restarts into iOS.
            _ => {
                say("Cancelling the resize");
                return match orchard_runtime::ramdisk_access::cancel(socket, executor.cache(), &device.id.0, Duration::from_secs(90)) {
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
                if std::mem::take(&mut removing) {
                    say("Removed the system snapshot");
                }
                // The system snapshot of iOS 12 to 14, as on the installers'
                // split screen: asked once, before the size; --remove-snapshot
                // answers it for scripts; without a terminal or it, it stays.
                if let Some((snapshot, orchard_flow::SnapshotOffer::Remove)) = layout.snapshot_offer().filter(|_| !snapshot_offered) {
                    snapshot_offered = true;
                    eprintln!();
                    say(&orchard_flow::snapshot_title(&layout));
                    say(&format!("{} It can't be brought back.", orchard_flow::snapshot_body(&layout, orchard_flow::SnapshotOffer::Remove)));
                    let approved = args.remove_snapshot
                        || (std::io::stdin().is_terminal() && {
                            eprint!("Remove the snapshot? Type yes to remove it, or press Enter to keep it: ");
                            let mut typed = String::new();
                            std::io::stdin().read_line(&mut typed)?;
                            matches!(typed.trim(), "yes" | "y" | "Y" | "YES" | "Yes")
                        });
                    if approved {
                        removing = true;
                        say("Removing the system snapshot");
                        send(Job::RemoveSnapshot { name: snapshot.name.clone() })?;
                        continue;
                    }
                }
                asked = true;
                let most = layout.total_gb.saturating_sub(layout.ipados_kept_gb());
                say(named(&format!("Storage {} GB. iPadOS has {} GB and needs at least {} GB: up to {} GB can go to Linux.", layout.total_gb, layout.ipados_gb, layout.ipados_kept_gb(), most)));
                let mut term = super::term::Term::beside();
                let gb = match args.size {
                    Some(gb) => gb,
                    // On a terminal with colours: on the bar, as in the installer.
                    None if term.can_choose() && most >= 1 => {
                        let view = super::split_bar::View {
                            total: layout.total_gb,
                            os: orchard_flow::for_device("iPadOS").to_owned(),
                            os_now: layout.ipados_gb,
                            os_used: layout.ipados_used_gb,
                            name: "Linux".to_owned(),
                            least: 1,
                            most,
                            after: layout.outside.iter().map(|p| (p.name.clone(), p.gb, if p.filesystem.eq_ignore_ascii_case("not inspected") { String::new() } else { p.filesystem.clone() })).collect(),
                        };
                        eprintln!();
                        term.drawn(&super::split_bar::there(&view, term.room().unwrap_or(79)));
                        eprintln!();
                        match term.choose_split(&view, layout.total_gb.saturating_sub(layout.ipados_gb)) {
                            Some(gb) => {
                                eprintln!();
                                gb
                            }
                            None => return Err(restart(Error::new(Code::InvalidInput, "no size chosen: nothing was changed"))),
                        }
                    }
                    None if std::io::stdin().is_terminal() => {
                        eprint!("GB for Linux (Enter to leave everything as it is): ");
                        let mut typed = String::new();
                        std::io::stdin().read_line(&mut typed)?;
                        match typed.trim().parse::<u32>() {
                            Ok(gb) => gb,
                            Err(_) => return Err(restart(Error::new(Code::InvalidInput, "no size given: nothing was changed"))),
                        }
                    }
                    None => return Err(restart(Error::new(Code::InvalidInput, "give the GB for Linux with --size: nothing was changed"))),
                };
                // What the split removes is approved first, as on the
                // installers' split screen.
                if !layout.outside.is_empty() && !args.erase_linux {
                    let what = named(&format!("{} partition(s) after iPadOS, an installed Linux, would be erased", layout.outside.len())).to_owned();
                    let agreed = std::io::stdin().is_terminal() && {
                        eprint!("{what}. Type yes to go on: ");
                        let mut typed = String::new();
                        std::io::stdin().read_line(&mut typed)?;
                        typed.trim() == "yes"
                    };
                    if !agreed {
                        return Err(restart(Error::new(Code::Refused, format!("{what}: nothing was changed")).hint("--erase-linux allows it")));
                    }
                }
                if gb == 0 || gb > most {
                    return Err(restart(Error::new(Code::InvalidInput, format!("{gb} GB is not between 1 and {most}: nothing was changed"))));
                }
                say(named(&format!("Shrinking iPadOS to leave {gb} GB for Linux")));
                send(Job::Split { omarchy_gb: gb })?;
                guard_interrupt();
                last = 0;
                let _ = last;
            }
            Event::SplitProgress(p) if p.measured_bytes != last => {
                last = p.measured_bytes;
                say(named(&format!("iPadOS is {:.2} GB, going to {:.2} GB", p.measured_bytes as f64 / 1e9, p.target_bytes as f64 / 1e9)));
            }
            // A split an earlier run started is still going: watched from here on.
            Event::SplitRunning { omarchy_gb, .. } if !asked => {
                asked = true;
                say(named(&format!("iPadOS is being resized to leave {omarchy_gb} GB for Linux")));
                guard_interrupt();
            }
            Event::SnapshotRefused(why) => return Err(restart(Error::new(Code::Refused, format!("{}: {why}", named("your iPad didn't remove the snapshot"))))),
            Event::SplitRefused(why) => return Err(restart(Error::new(Code::Refused, why))),
            Event::SplitFinished { ok: false } => return Err(restart(Error::new(Code::Refused, "the split stopped"))),
            Event::SplitFinished { ok: true } => break args.size,
            _ => {}
        }
    };
    say(named("Done. Restarting into iPadOS"));
    let (done, answered) = std::sync::mpsc::channel();
    send(Job::Restart(done))?;
    let _ = answered.recv_timeout(Duration::from_secs(20));
    let _ = gb;
    Ok(Started { board: board.name, route: "ramdisk".into(), version: String::new(), seconds: started.elapsed().as_secs_f64(), removed: false }.into())
}

/// Ctrl-C presses since [`guard_interrupt`]: the split's loop reads them.
static INTERRUPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The A11 (iPhone 8, 8 Plus, X): its Secure Enclave unlocks the data volume
/// in a boot of ours only when no passcode was set since the last restore.
/// One set right now is read off the phone (`now`, while iOS runs) and
/// refused; the history can't be read, so the owner is asked. The same goes
/// for palera1n there. An iPhone 8 with a passcode set once and removed
/// came back unharmed from both (2026-12-21); one with years of passcode
/// use lost its iOS on the ramdisk's earlier direct start (2026-12-20).
fn a11_passcode_question(now: Option<bool>) -> Result<()> {
    if now == Some(true) {
        return Err(Error::new(Code::Refused, "this can't start on this iPhone while a passcode or Face ID / Touch ID is set").hint("turn it off in Settings (Face ID / Touch ID & Passcode); nothing was changed"));
    }
    if !std::io::stdin().is_terminal() {
        return Err(Error::new(Code::InvalidInput, "on this iPhone the command asks about the passcode first, which needs a terminal: nothing was changed"));
    }
    eprintln!("On this iPhone this works only if no passcode was set since it was last restored. If one was set, even once and removed again, it fails, and iOS may stop starting and need a restore, which erases it.");
    eprint!("Type yes if no passcode was set since the last restore: ");
    let mut typed = String::new();
    std::io::stdin().read_line(&mut typed)?;
    match matches!(typed.trim(), "yes" | "y" | "Y" | "YES" | "Yes") {
        true => Ok(()),
        false => Err(Error::new(Code::Refused, "nothing was changed")),
    }
}

/// Waits for Enter on the terminal and then restarts the device running
/// iOS into recovery mode. Ends without reading anything once the flag is
/// set (the device is in DFU mode): a later question finds its answer.
fn enter_recovery_on_enter(udid: String, socket: std::path::PathBuf) -> (std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>) {
    use std::sync::atomic::Ordering;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let waiting = std::thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd, for the time given.
            if unsafe { libc::poll(&mut fd, 1, 200) } <= 0 || fd.revents & libc::POLLIN == 0 {
                continue;
            }
            let mut typed = String::new();
            if std::io::stdin().read_line(&mut typed).is_err() {
                return;
            }
            match orchard_runtime::lockdown::enter_recovery(&socket, &udid) {
                Ok(()) => eprintln!("It restarts into recovery mode. Put it into DFU mode when its screen shows the cable"),
                Err(e) => eprintln!("It couldn't be restarted into recovery mode ({e}). Put it into DFU mode now"),
            }
            return;
        }
    });
    (stop, waiting)
}

extern "C" fn on_interrupt(_signal: libc::c_int) {
    INTERRUPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// From here on Ctrl-C does not end the run at once: while the storage is
/// resized, the first one is answered with what is going on, and only a
/// second one quits (the device finishes the resize by itself either way).
fn guard_interrupt() {
    INTERRUPTS.store(0, std::sync::atomic::Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t);
    }
}

#[cfg(test)]
mod route_choice_tests {
    use super::{route_choices, route_names};
    use orchard_flow::{Access, Device, DeviceId, Helper, Model, OsVersion, Routes, Sequence, Start, Support, Version};

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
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
    fn the_ramdisk_route_is_offered_first_where_the_data_puts_it_first() {
        assert_eq!(names(&device("17.7.11", false, true)), ["ramdisk", "palera1n", "dopamine"]);
        assert_eq!(names(&device("12.5.8", false, true)), ["ramdisk", "amethyst", "checkra1n"]);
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
