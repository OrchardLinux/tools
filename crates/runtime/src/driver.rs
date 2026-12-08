//! Runs the flow: polls USB, steps the flow with every event, carries out
//! its effects and sends timeouts (it keeps no state across launches). The headless runner
//! and the graphical app both drive the installer through this; they differ
//! only in how they show the flow ([`Observer`]) and where user input comes
//! from (events sent to [`Handle::events`]).
use crate::companion::{self, Job as CompanionJob};
use crate::exec::Executor;
use crate::external_resize::journal::LinuxRouteBinding;
use crate::install::{self as installing, Job};
use crate::install_guard::InstallGuard;
use crate::{records, usb_access, Watcher};
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_flow::{step, App, Effect, Event, Flow, UsbMode};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// How long a device in normal mode may go unanswered after it is plugged
/// in before it counts as not responding: ORCHARD_UNRESPONSIVE_SECONDS, else 10.
fn unresponsive_after() -> Duration {
    let seconds = std::env::var("ORCHARD_UNRESPONSIVE_SECONDS").ok().and_then(|s| s.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s >= 0.);
    Duration::from_secs_f64(seconds.unwrap_or(10.).min(600.))
}

/// How the installer runs.
#[derive(Debug, Clone)]
pub struct Options {
    pub app: App,
    /// Board data to use instead of the release's own (development).
    pub data: Option<PathBuf>,
    /// The release index (from the stamp).
    pub index: Option<String>,
    /// A local release build instead of the published one.
    pub local: Option<PathBuf>,
    /// A companion directory instead of the built-in one (development).
    pub companion: Option<PathBuf>,
    /// A Pongo to use instead of the release's (testing a build).
    pub pongo: Option<PathBuf>,
    /// An m1n1 for the launcher to start instead of the published one.
    pub m1n1: Option<PathBuf>,
    /// Start a qualified ARM installed default through loader autoboot.
    /// Listing, explicit selection and ordinary arm64 launch retain the proxy.
    pub autonomous_launch: bool,
    /// Exact P105 resize and receiver evidence for the normal installer.
    pub install_guard: Option<InstallGuard>,
    /// A platform whose layer is a file on this computer, installed in
    /// place of the release's own (a kernel built here).
    pub platform: Option<orchard_boards::release::Platform>,
    /// Install into this disk file instead of the device's storage (`--disk`).
    pub disk_file: Option<crate::disk_file::DiskFile>,
    /// The boot route to take (`--boot`); None: ORCHARD_BOOT, else the
    /// first in the board data that fits the device.
    pub boot: Option<String>,
    /// The one device this run is for; any other is not worked on.
    pub only: Option<crate::Only>,
    /// Download and build assets; off only to watch the flow without work.
    pub fetch: bool,
    /// Act on the device: palera1n boots, splitting, installing. Off, those
    /// effects are reported and skipped, so the flow can be clicked through
    /// safely with a real device attached.
    pub live: bool,
    pub cache: PathBuf,
}

impl Options {
    pub fn new(app: App) -> Options {
        Options {
            app,
            data: None,
            index: None,
            local: None,
            companion: None,
            pongo: None,
            boot: None,
            m1n1: None,
            autonomous_launch: false,
            install_guard: None,
            platform: None,
            disk_file: None,
            only: None,
            fetch: true,
            live: false,
            // orchard's cache (the cache crate's place, or ORCHARD_CACHE),
            // shared with resize-apfs and the command line.
            cache: std::env::var_os("ORCHARD_CACHE")
                .map(PathBuf::from)
                .or_else(|| orchard_cache::store::default_dir().ok())
                .unwrap_or_else(|| std::env::temp_dir().join("orchard")),
        }
    }

    /// The executor these options describe.
    pub fn executor(&self, events: Sender<Event>) -> Result<Executor> {
        let mut executor = Executor::new(self.data.as_deref(), &self.cache, events);
        if let Some(index) = &self.index {
            executor = executor.with_index(index);
        }
        if let Some(local) = &self.local {
            executor = executor.with_local_release(local)?;
        }
        if let Some(dir) = &self.companion {
            executor = executor.with_companion(dir);
        }
        if let Some(pongo) = &self.pongo {
            executor = executor.with_pongo(pongo);
        }
        if let Some(boot) = &self.boot {
            executor = executor.with_boot(boot);
        }
        if let Some(m1n1) = &self.m1n1 {
            executor = executor.with_m1n1(m1n1);
        }
        if let Some(platform) = &self.platform {
            executor = executor.with_platform_layer(platform.clone());
        }
        if let Some(disk) = &self.disk_file {
            executor = executor.with_disk_file(disk.clone());
        }
        Ok(executor)
    }
}

/// What a front end is told while the flow runs. Called on the driver's
/// thread.
pub trait Observer: Send + 'static {
    /// The flow right after an event, before its effects are carried out.
    fn stepped(&mut self, _flow: &Flow) {}
    /// The flow after every event.
    fn changed(&mut self, flow: &Flow);
    /// Each effect, before it is carried out.
    fn effect(&mut self, _effect: &Effect) {}
    /// Each USB event, before the flow sees it.
    fn usb(&mut self, _event: &Event) {}
    /// Something that went wrong outside the flow (USB access).
    fn problem(&mut self, message: &str) {
        eprintln!("{message}");
    }
    /// The flow is done (the system started and the user closed the app).
    fn quit(&mut self) {
        std::process::exit(0)
    }
}

/// A running driver.
#[derive(Clone)]
pub struct Handle {
    /// Send user input (Continue, Skip, the account …) here.
    pub events: Sender<Event>,
    pub executor: Executor,
    install_guard: Option<InstallGuard>,
}

struct PreparedState {
    options: Options,
    events: Sender<Event>,
    receiver: Receiver<Event>,
    executor: Executor,
}

/// A driver whose release state and event channel are ready for work that
/// must finish before the USB flow starts.
///
/// [`executor`](PreparedDriver::executor) returns a clone that shares the
/// exact resolved release state with the driver. Starting consumes this
/// value, so another driver cannot be started from the same channel.
pub struct PreparedDriver {
    state: Option<PreparedState>,
}

impl PreparedDriver {
    /// The executor the driver will use, with shared release and cache state.
    pub fn executor(&self) -> Executor {
        self.state.as_ref().expect("prepared driver state").executor.clone()
    }

    /// Attaches the completed resize coordinator's install guard before the
    /// USB flow starts. A prepared driver accepts one guard.
    pub fn set_install_guard(&mut self, guard: InstallGuard) -> Result<()> {
        let state = self.state.as_mut().ok_or_else(prepared_consumed)?;
        if state.options.install_guard.is_some() {
            return Err(Error::new(
                Code::Refused,
                "this prepared driver already has an install guard",
            ));
        }
        state.options.install_guard = Some(guard);
        Ok(())
    }

    /// A completed durable install resumes only the launcher; it must never
    /// enter the install flow or write a second receiver Plan.
    pub fn resume_installed_launch(&mut self) -> Result<()> {
        let state = self.state.as_mut().ok_or_else(prepared_consumed)?;
        state.options.install_guard.as_ref()
            .ok_or_else(|| Error::new(Code::Refused, "resuming launch requires the completed install guard"))?
            .require_complete()?;
        state.options.app = App::Launcher;
        state.options.autonomous_launch = true;
        Ok(())
    }
    fn take_state(&mut self) -> Result<PreparedState> {
        self.state.take().ok_or_else(prepared_consumed)
    }

    /// Starts the prepared driver on its own thread.
    pub fn start(mut self, observer: impl Observer) -> Result<Handle> {
        let state = self.take_state()?;
        start_prepared(state, observer)
    }
}

fn prepared_consumed() -> Error {
    Error::new(
        Code::Refused,
        "this prepared driver has already been started",
    )
}

impl Handle {
    /// Requires the guarded receiver and durable journal to have completed
    /// before a front end requests post-install launch.
    pub fn require_install_complete(&self) -> Result<()> {
        match &self.install_guard {
            Some(guard) => guard.require_complete(),
            None => Ok(()),
        }
    }
}

/// Starts the demo script instead of the driver: no USB, no work, no device
/// (see demo.rs). Its handle has an executor only for the release's name.
pub fn start_demo(options: Options, observer: impl Observer) -> Result<Handle> {
    let (tx, rx) = mpsc::channel();
    let executor = options.executor(tx.clone())?;
    let handle = Handle { events: tx.clone(), executor, install_guard: options.install_guard.clone() };
    let app = options.app;
    std::thread::spawn(move || crate::demo::run(app, observer, rx, tx));
    Ok(handle)
}

/// Prepares the driver's channel and executor. Board data is opened at
/// [`PreparedDriver::start`] after any coordinator has frozen its source.
pub fn prepare(options: Options) -> Result<PreparedDriver> {
    crate::flags::log_active();
    let (tx, rx) = mpsc::channel();
    let executor = options.executor(tx.clone())?;
    Ok(PreparedDriver {
        state: Some(PreparedState {
            options,
            events: tx,
            receiver: rx,
            executor,
        }),
    })
}

fn open_prepared_catalog(executor: &Executor) -> Result<Catalog> {
    executor.catalog()
}

fn authenticate_prepared_catalog(
    executor: &Executor,
    guard: Option<&InstallGuard>,
) -> Result<Catalog> {
    require_start_board_data(executor, guard)?;
    let catalog = open_prepared_catalog(executor)?;
    executor.check_boot()?;
    require_start_board_data(executor, guard)?;
    Ok(catalog)
}

fn start_prepared(state: PreparedState, observer: impl Observer) -> Result<Handle> {
    let PreparedState {
        options,
        events: tx,
        receiver: rx,
        executor,
    } = state;
    let catalog = authenticate_prepared_catalog(&executor, options.install_guard.as_ref())?;
    let handle = Handle { events: tx.clone(), executor: executor.clone(), install_guard: options.install_guard.clone() };
    let install_guard = options.install_guard.clone();
    let driver = Driver {
        app: options.app,
        fetch: options.fetch,
        live: options.live,
        only: options.only.clone(),
        jobs: installing::spawn(executor.clone(), tx.clone(), install_guard.clone()),
        launcher_jobs: crate::launcher::spawn(executor.clone(), tx.clone()),
        autonomous_launch: options.autonomous_launch,
        install_guard,
        companion_jobs: companion::spawn(tx.clone(), options.cache.join("logs")),
        udids: Default::default(),
        app_options: orchard_flow::Options::default(),
        login: Default::default(),
        checkra1n: Default::default(),
        executor,
        events: tx,
        observer,
    };
    std::thread::spawn(move || driver.run(catalog, rx));
    Ok(handle)
}

fn require_start_board_data(executor: &Executor, guard: Option<&InstallGuard>) -> Result<()> {
    match guard {
        Some(guard) => {
            let receipt = executor.frozen_board_data_receipt()?;
            guard.require_board_data(&receipt)
        }
        None => executor.require_frozen_board_data_if_present(),
    }
}

/// Starts the driver on its own thread. Fails before starting when the
/// board data can't be had (no `--data`, no network and nothing cached).
pub fn start(options: Options, observer: impl Observer) -> Result<Handle> {
    prepare(options)?.start(observer)
}

/// What the sign-in screens say when Apple, or the way to it, said no.
fn refusal(why: &str, code: bool) -> String {
    let lower = why.to_lowercase();
    if lower.contains("network") || lower.contains("connect") || lower.contains("timed out") || lower.contains("in time") || lower.contains("resolve") {
        "Couldn't reach Apple. Check this computer's internet connection.".into()
    } else if code {
        "Apple didn't accept this code.".into()
    } else if lower.contains("entered incorrectly") || lower.contains("password") || lower.contains("account") {
        "Apple didn't accept this Apple ID or password.".into()
    } else {
        why.to_owned()
    }
}

/// Sends a device running iOS into recovery mode, on a thread of its own.
/// A device that is locked or hasn't trusted this computer yet is asked
/// again for a minute; why it didn't go comes back as Event::RecoveryFailed.
fn enter_recovery(udid: Option<String>, events: Sender<Event>) {
    std::thread::spawn(move || {
        let Some(udid) = udid else {
            let _ = events.send(Event::RecoveryFailed("the device is not known to usbmuxd".into()));
            return;
        };
        let socket = std::path::Path::new(crate::usbmux::SOCKET);
        let mut told = false;
        for _ in 0..20 {
            match crate::lockdown::enter_recovery(socket, &udid) {
                Ok(()) => {
                    eprintln!("{} lockdown: restart into recovery mode sent", crate::install::stamp());
                    return;
                }
                // Off USB: it has left iOS.
                Err(e) if e.code == orchard_cache::Code::NotFound => return,
                Err(e) => {
                    eprintln!("{} lockdown: restart into recovery mode: {e}", crate::install::stamp());
                    if !std::mem::replace(&mut told, true) {
                        let _ = events.send(Event::RecoveryFailed(e.to_string()));
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

struct Driver<O: Observer> {
    app: App,
    fetch: bool,
    live: bool,
    only: Option<crate::Only>,
    executor: Executor,
    events: Sender<Event>,
    jobs: Sender<Job>,
    launcher_jobs: Sender<crate::launcher::Job>,
    autonomous_launch: bool,
    install_guard: Option<InstallGuard>,
    companion_jobs: Sender<CompanionJob>,
    /// The UDID each device had while it ran iOS, for what is asked of it there.
    udids: std::collections::BTreeMap<orchard_flow::DeviceId, String>,
    /// The Options as they start; the environment's switches count until
    /// the user changes one.
    app_options: orchard_flow::Options,
    /// An Apple sign-in that waits for its code.
    login: std::sync::Arc<std::sync::Mutex<Option<crate::access_dopamine::Login>>>,
    /// The session of checkra1n's helper, until it is taken off again.
    checkra1n: std::sync::Arc<std::sync::Mutex<Option<crate::access_checkra1n::Companion>>>,
    observer: O,
}

/// Whether `board` has the exact loader-only launch path. A valid arm64
/// board returns false so its ordinary proxy launch stays unchanged. A
/// 32-bit board with incomplete data or another route fails closed.
pub fn autonomous_capability(executor: &Executor, board: &str) -> Result<bool> {
    let catalog = executor.catalog()?;
    let found = catalog.board(board)?;
    let chip = catalog.chip(found.chip)?;
    if chip.architecture == "arm64" {
        return Ok(false);
    }
    if chip.architecture != "arm" || chip.image_format != "img3" {
        return Err(orchard_cache::Error::new(
            orchard_cache::Code::Unsupported,
            format!(
                "{board} has architecture {:?} and image format {:?}; autonomous launch requires 32-bit ARM IMG3",
                chip.architecture, chip.image_format
            ),
        ));
    }
    let route = executor.boot_route(board)?;
    if route.name != "ibss" {
        return Err(orchard_cache::Error::new(
            orchard_cache::Code::Unsupported,
            format!(
                "{board} resolves the {} boot route; autonomous launch requires ibss",
                route.name
            ),
        ));
    }
    Ok(true)
}

fn launcher_job(
    app: App,
    autonomous_requested: bool,
    ask_entry: bool,
    capability: impl FnOnce() -> std::result::Result<bool, String>,
    retained: impl FnOnce() -> std::result::Result<Option<LinuxRouteBinding>, String>,
    device: orchard_flow::Device,
) -> std::result::Result<crate::launcher::Job, String> {
    if !autonomous_requested || ask_entry {
        return Ok(crate::launcher::Job::List(device));
    }
    match capability() {
        Ok(true) => Ok(crate::launcher::Job::Autonomous {
            device,
            retained: retained()?,
        }),
        Ok(false) if app == App::Launcher => Ok(crate::launcher::Job::List(device)),
        Ok(false) => Err(format!(
            "{} does not support post-install autonomous launch; --launch requires a 32-bit ARM IMG3 board using ibss",
            device.board
        )),
        Err(error) => Err(format!(
            "could not resolve autonomous launch for {}: {error}",
            device.board
        )),
    }
}

fn gate_guarded_launch(
    flow: &Flow,
    event: Event,
    complete: impl FnOnce() -> Result<()>,
    persist: impl FnOnce(&orchard_flow::LaunchReceipt) -> Result<()>,
) -> std::result::Result<Event, String> {
    match event {
        Event::LaunchInstalled => complete()
            .map(|()| Event::LaunchInstalled)
            .map_err(|error| error.to_string()),
        Event::AutonomousStarted(receipt)
            if matches!(flow.state, orchard_flow::State::Launching { .. }) =>
        {
            persist(&receipt)
                .map(|()| Event::AutonomousStarted(receipt))
                .map_err(|error| error.to_string())
        }
        event => Ok(event),
    }
}

impl<O: Observer> Driver<O> {
    /// Hands a start what the Options chose. `system`: it starts the
    /// install system or an installed one (the helper has its own tool).
    fn choose(&self, next: &Flow, system: bool) {
        // The route: the Options' choice, or the only way from where the
        // device is (pwned DFU mode).
        let pwned = next.ctx().at == Some(UsbMode::PwnedDfu);
        let o = &next.options;
        let route = match next.start_method().filter(|_| system && (o.start.is_some() || pwned)) {
            Some(orchard_flow::Start::Palera1n) => Some("palera1n"),
            Some(orchard_flow::Start::Checkra1n) => Some("checkra1n"),
            Some(orchard_flow::Start::Ibss) => Some("ibss"),
            None => None,
        };
        crate::flags::choose_boot(route);
        // How the tools are run, once the user changed that; until then
        // the environment's switches count.
        if self.app_options != *o {
            crate::flags::choose(crate::flags::Chosen {
                palera1n_two: o.palera1n == orchard_flow::Palera1n::Two,
                port_reset: Some(Duration::from_secs(u64::from(o.port_reset.unwrap_or(0)))),
                busy_cpu: o.busy_cpu,
            });
        }
    }

    fn feed(&mut self, flow: Flow, event: Event) -> Flow {
        let event = match &self.install_guard {
            Some(guard) => match gate_guarded_launch(
                &flow,
                event,
                || guard.require_complete(),
                |receipt| guard.persist_autonomous_launch(receipt).map(drop),
            ) {
                Ok(event) => event,
                Err(error) => {
                    self.observer.problem(&format!("failed: {error}"));
                    self.observer.changed(&flow);
                    return flow;
                }
            },
            None => event,
        };
        // Failures carry their reason only in the event: keep it.
        if matches!(event, Event::ChainFailed(_) | Event::AssetFailed(..) | Event::SplitRefused(_) | Event::InstallFinished { ok: false } | Event::SplitFinished { ok: false }) {
            self.observer.problem(&format!("failed: {event:?}"));
        }
        let (next, effects) = step(self.app, flow, event);
        self.observer.stepped(&next);
        for effect in effects {
            self.observer.effect(&effect);
            let acts_on_device = matches!(
                effect,
                Effect::BootInstallEnv(_)
                    | Effect::BootIpadosWithOverlay(_)
                    | Effect::StartSplit { .. }
                    | Effect::PrepareInstall
                    | Effect::StartInstall(_)
                    | Effect::RestartStream
                    | Effect::ListEntries(_)
                    | Effect::BootEntry(_)
                    | Effect::PrepareRecovery(_)
                    | Effect::RestartFromRecovery(_)
                    | Effect::EnterRecovery(_)
                    | Effect::InstallHelper(_)
                    | Effect::InstallHelperAgain(_)
                    | Effect::RemoveHelper(_)
            );
            if acts_on_device && !self.live {
                self.observer.problem(&format!("not live: skipped {effect:?} (run with --live to act on the device)"));
                continue;
            }
            match effect {
                Effect::Notify(text) => records::notify(&text),
                Effect::RequestUsbAccess => {
                    let events = self.events.clone();
                    std::thread::spawn(move || match usb_access::request() {
                        Ok(()) => drop(events.send(Event::UsbAccessGranted)),
                        Err(e) => eprintln!("usb access: {e}"),
                    });
                }
                Effect::RestartIpad => {
                    // Before quitting: wait (briefly) until the companion took it.
                    let (tx, rx) = mpsc::channel();
                    if self.companion_jobs.send(CompanionJob::Restart(tx)).is_ok() {
                        let _ = rx.recv_timeout(Duration::from_secs(3));
                    }
                }
                Effect::Quit => {
                    // Nothing it started outlives the window.
                    crate::terminal::stop_all();
                    self.observer.quit()
                }
                Effect::PrepareInstall => drop(self.jobs.send(Job::Prepare)),
                Effect::StartInstall(account) => drop(self.jobs.send(Job::Start(account))),
                Effect::RestartStream => drop(self.jobs.send(Job::Restart)),
                Effect::ListEntries(_) => {
                    self.choose(&next, true);
                    if let Some(device) = next.state.device() {
                        let job = launcher_job(
                            self.app,
                            self.autonomous_launch,
                            next.ask_entry,
                            || {
                                autonomous_capability(&self.executor, &device.board)
                                    .map_err(|error| error.to_string())
                            },
                            || match &self.install_guard {
                                Some(guard) => guard
                                    .retained_linux_route()
                                    .map(Some)
                                    .map_err(|error| error.to_string()),
                                None => Ok(None),
                            },
                            device.clone(),
                        );
                        match job {
                            Ok(job) => drop(self.launcher_jobs.send(job)),
                            Err(error) => drop(self.events.send(Event::ChainFailed(error))),
                        }
                    }
                }
                Effect::BootEntry(id) => drop(self.launcher_jobs.send(crate::launcher::Job::Boot(id))),
                Effect::StartSplit { omarchy_gb } => drop(self.companion_jobs.send(CompanionJob::Split { omarchy_gb })),
                Effect::RefreshLayout => drop(self.companion_jobs.send(CompanionJob::Refresh)),
                Effect::RemoveSnapshot { name } => drop(self.companion_jobs.send(CompanionJob::RemoveSnapshot { name: name.clone() })),
                Effect::RenameSnapshot { name } => drop(self.companion_jobs.send(CompanionJob::RenameSnapshot { name: name.clone() })),
                Effect::PrepareRecovery(id) => crate::recovery_mode::spawn(id, false, self.events.clone()),
                Effect::RestartFromRecovery(id) => crate::recovery_mode::spawn(id, true, self.events.clone()),
                Effect::BootInstallEnv(_) | Effect::BootIpadosWithOverlay(_) => {
                    self.choose(&next, matches!(effect, Effect::BootInstallEnv(_)));
                    // checkra1n's helper (iOS 12 to 14): iOS as it starts it,
                    // and the companion's helper put there for this session.
                    if matches!(effect, Effect::BootIpadosWithOverlay(_)) && next.helper() == Some(orchard_flow::Helper::Checkra1n) {
                        let (executor, events, jobs, slot) = (self.executor.clone(), self.events.clone(), self.companion_jobs.clone(), self.checkra1n.clone());
                        let device = next.state.device().cloned();
                        std::thread::spawn(move || {
                            let token = crate::overlay::Identity::random().token_hex();
                            // The chip from the board data, for what a failure says.
                            let soc = device
                                .as_ref()
                                .and_then(|d| executor.catalog().and_then(|c| c.chip(c.board(&d.board)?.chip)).ok())
                                .map(|chip| chip.soc)
                                .unwrap_or_default();
                            let ecid = device.as_ref().map(|d| d.id.0.clone());
                            let started = crate::overlay::Companion::embedded()
                                .and_then(|companion| crate::access_checkra1n::companion(&executor, &soc, ecid.as_deref(), &companion.helper, &token, orchard_flow::system_name()));
                            match (started, device) {
                                (Ok(session), Some(device)) => {
                                    let _ = jobs.send(CompanionJob::Attach { udid: session.udid.clone(), device, token });
                                    *slot.lock().expect("checkra1n") = Some(session);
                                }
                                (Ok(_), None) => {}
                                (Err(e), _) => drop(events.send(Event::ChainFailed(e.to_string()))),
                            }
                        });
                        continue;
                    }
                    self.executor.run(&effect, next.state.device())
                }
                // Work the flow asks for that nothing does yet: the flow
                // goes on when the device gets there another way (a restart
                // into recovery mode by hand), and the helper app says so.
                Effect::EnterRecovery(id) => enter_recovery(self.udids.get(&id).cloned(), self.events.clone()),
                Effect::RemoveHelper(_) => {
                    let slot = self.checkra1n.clone();
                    std::thread::spawn(move || {
                        if let Some(session) = slot.lock().expect("checkra1n").take() {
                            if let Err(e) = session.remove() {
                                eprintln!("{} checkra1n: the helper stays on the device until the next session: {e}", crate::install::stamp());
                            }
                        }
                    });
                }
                // The helper app (Dopamine, Amethyst): signed and installed
                // on a thread of its own; once it is there, the companion's
                // connection is tried with its token.
                Effect::InstallHelper(ref id) | Effect::InstallHelperAgain(ref id) => {
                    let again = matches!(effect, Effect::InstallHelperAgain(_));
                    let host = match next.helper() {
                        Some(orchard_flow::Helper::Amethyst) => crate::access_dopamine::Host::Amethyst,
                        _ => crate::access_dopamine::Host::Dopamine,
                    };
                    let (udid, device) = (self.udids.get(id).cloned(), next.state.device().cloned());
                    let (executor, events, jobs) = (self.executor.clone(), self.events.clone(), self.companion_jobs.clone());
                    std::thread::spawn(move || {
                        let (Some(udid), Some(device)) = (udid, device) else {
                            let _ = events.send(Event::HelperFailed("the device is not known to usbmuxd".into()));
                            return;
                        };
                        if again {
                            crate::helper_app::forget(&executor, &udid);
                        }
                        // Each step, for the Details beside the wait.
                        let lines = std::sync::Mutex::new(Vec::new());
                        let say = |step: &str| {
                            let mut lines = lines.lock().expect("lines lock");
                            lines.push(step.to_owned());
                            let _ = events.send(Event::StartLog(lines.clone()));
                        };
                        let _ = events.send(match crate::helper_app::install(&executor, &udid, host, &say) {
                            crate::helper_app::Outcome::Installed { token } => {
                                let _ = jobs.send(CompanionJob::Attach { udid, device, token });
                                Event::HelperInstalled
                            }
                            crate::helper_app::Outcome::NeedsSignIn => Event::HelperNeedsSignIn,
                            crate::helper_app::Outcome::Failed(why) => Event::HelperFailed(why),
                        });
                    });
                }
                Effect::SignIn { apple_id, password } => {
                    let (executor, events, slot) = (self.executor.clone(), self.events.clone(), self.login.clone());
                    std::thread::spawn(move || {
                        let event = match crate::access_dopamine::login(&executor, &apple_id, &password) {
                            Ok(mut login) => match login.next(Duration::from_secs(120)) {
                                crate::access_dopamine::Asked::Code => {
                                    *slot.lock().expect("login") = Some(login);
                                    Event::SignInNeedsCode
                                }
                                crate::access_dopamine::Asked::Done => Event::SignedIn,
                                crate::access_dopamine::Asked::Refused(why) => Event::SignInRefused(refusal(&why, false)),
                            },
                            Err(e) => Event::SignInRefused(refusal(&e.to_string(), false)),
                        };
                        let _ = events.send(event);
                    });
                }
                Effect::SubmitCode(code) => {
                    let (events, slot) = (self.events.clone(), self.login.clone());
                    std::thread::spawn(move || {
                        let Some(mut login) = slot.lock().expect("login").take() else {
                            let _ = events.send(Event::SignInRefused("The sign-in ended. Sign in again.".into()));
                            return;
                        };
                        let event = match login.code(&code).map(|()| login.next(Duration::from_secs(120))) {
                            Ok(crate::access_dopamine::Asked::Done) => Event::SignedIn,
                            // Asked again: that code wasn't it.
                            Ok(crate::access_dopamine::Asked::Code) => {
                                *slot.lock().expect("login") = Some(login);
                                Event::CodeRefused(refusal("", true))
                            }
                            Ok(crate::access_dopamine::Asked::Refused(why)) => Event::CodeRefused(refusal(&why, true)),
                            Err(e) => Event::CodeRefused(refusal(&e.to_string(), true)),
                        };
                        let _ = events.send(event);
                    });
                }
                effect if self.fetch => {
                    // Which tools: the ones of the helper and start in effect.
                    if effect == Effect::Fetch(orchard_flow::Asset::Palera1n) {
                        self.executor.want(crate::exec::tools_of(self.app, &next));
                    }
                    self.executor.run(&effect, next.state.device())
                }
                _ => {}
            }
        }
        self.observer.changed(&next);
        next
    }

    fn run(mut self, catalog: Catalog, rx: Receiver<Event>) {
        let mut watcher = Watcher::default();
        // Devices whose lockdown failure was already logged (it retries every poll).
        let mut lockdown_logged = std::collections::BTreeSet::new();
        // When each unanswered device may be asked again: not every poll,
        // which floods iPadOS with half-open connections while it doesn't answer.
        let mut lockdown_next: std::collections::BTreeMap<String, Instant> = std::collections::BTreeMap::new();
        // Lockdown answers come from a thread of their own: a device that
        // doesn't answer must not hold up the loop (USB, events) for its timeout.
        let (asked_tx, asked_rx) = mpsc::channel::<(String, std::result::Result<crate::lockdown::Answers, String>)>();
        let mut asking = std::collections::BTreeSet::new();
        let mut unresponsive = false;
        let unresponsive_after = unresponsive_after();
        // Since when each device in normal mode has been plugged in, and
        // which of them failed to answer: a device that was just plugged in
        // fails the first questions while usbmuxd and iPadOS set up, which
        // is not yet "not responding".
        let mut plugged_since: std::collections::BTreeMap<String, Instant> = std::collections::BTreeMap::new();
        let mut failed = std::collections::BTreeSet::new();
        // The devices the flow was last told about (Event::Others).
        let mut others_told: Vec<orchard_flow::Other> = Vec::new();
        // Sightings in normal or recovery mode wait a moment: a device passes
        // through them on its way to DFU, and screens shouldn't flicker.
        let mut pending: std::collections::BTreeMap<orchard_flow::DeviceId, (Event, Instant)> = std::collections::BTreeMap::new();
        let mut flow = self.feed(Flow::new(), Event::Started);
        // Linux: the user's account can't reach the device until the udev rule is in.
        if usb_access::needed() {
            flow = self.feed(flow, Event::UsbAccessDenied);
        }
        // When the current wait began, for its timeout: a new state, or a new
        // timer within one (the grace period on 1.2, each phase of the
        // guided run from recovery mode).
        let wait_key = |flow: &Flow| (std::mem::discriminant(&flow.state), orchard_flow::timer(&flow.state).map(|(name, _)| name));
        let mut waiting = (wait_key(&flow), Instant::now(), false);
        let mut next_poll = Instant::now();
        // Where the device named for this run (Options::only) was last seen.
        let mut named_at: Option<String> = None;
        // The devices this run holds, so that no other work touches them.
        let mut held = crate::held::Held::default();
        loop {
            let kind = wait_key(&flow);
            if kind != waiting.0 {
                waiting = (kind, Instant::now(), false);
            }
            if let Some(limit) = orchard_flow::timeout(&flow.state) {
                if !waiting.2 && waiting.1.elapsed() >= limit {
                    waiting.2 = true;
                    flow = self.feed(flow, Event::Timeout);
                }
            }
            if Instant::now() >= next_poll {
                next_poll = Instant::now() + Duration::from_millis(500);
                match orchard_usb::list() {
                    Ok(devices) => {
                        // Answers that came in since the last poll.
                        while let Ok((udid, answers)) = asked_rx.try_recv() {
                            asking.remove(&udid);
                            match answers {
                                Ok(answers) => watcher.learn(&udid, answers),
                                // usbmuxd may not have it yet: ask again in a while.
                                Err(e) => {
                                    failed.insert(udid.clone());
                                    if lockdown_logged.insert(udid.clone()) {
                                        self.observer.problem(&format!("lockdown: {e} (retrying)"));
                                    }
                                }
                            }
                        }
                        // A device plugged in running iPadOS: ask it who it is,
                        // one question at a time, at most every 5 s.
                        for usb in devices.iter().filter(|d| d.mode == orchard_usb::Mode::Normal) {
                            let due = |u: &str| lockdown_next.get(u).is_none_or(|t| Instant::now() >= *t);
                            if let Some(udid) = usb.identity.udid.clone().filter(|u| !watcher.knows(u) && due(u) && !asking.contains(u)) {
                                lockdown_next.insert(udid.clone(), Instant::now() + Duration::from_secs(5));
                                asking.insert(udid.clone());
                                let tx = asked_tx.clone();
                                std::thread::spawn(move || {
                                    let answers = crate::lockdown::ask(std::path::Path::new(crate::usbmux::SOCKET), &udid).map_err(|e| e.to_string());
                                    let _ = tx.send((udid, answers));
                                });
                            }
                        }
                        // A device unplugged starts again when it comes back.
                        let plugged: std::collections::BTreeSet<String> =
                            devices.iter().filter(|d| d.mode == orchard_usb::Mode::Normal).filter_map(|d| d.identity.udid.clone()).collect();
                        plugged_since.retain(|u, _| plugged.contains(u));
                        failed.retain(|u| plugged.contains(u));
                        for udid in &plugged {
                            plugged_since.entry(udid.clone()).or_insert_with(Instant::now);
                        }
                        // An iPad running iPadOS that was asked, never answered,
                        // and has been plugged in for longer than it takes to answer.
                        let silent = plugged.iter().any(|u| {
                            !watcher.knows(u) && failed.contains(u) && plugged_since.get(u).is_some_and(|t| t.elapsed() >= unresponsive_after)
                        });
                        if silent != unresponsive {
                            unresponsive = silent;
                            flow = self.feed(flow, Event::Unresponsive(silent));
                        }
                        // With one device named, the flow hears of no other.
                        // A device that does not tell its ECID (the installed
                        // system, Pongo) is the named one at the port it was at.
                        if let Some(only) = &self.only {
                            let told = devices.iter().find(|d| watcher.ecid(d).is_some_and(|ecid| only.is(d, Some(&ecid))));
                            if let Some(device) = told {
                                named_at = Some(device.location.clone());
                            }
                        }
                        let (named, unnamed): (Vec<_>, Vec<_>) = devices.iter().cloned().partition(|d| {
                            self.only.as_ref().is_none_or(|only| {
                                let ecid = watcher.ecid(d);
                                only.is(d, ecid.as_deref()) || (ecid.is_none() && named_at.as_deref() == Some(d.location.as_str()))
                            })
                        });
                        // A device running iOS says who it is a moment after it
                        // shows up: until then it is not known to be another.
                        let asked = |d: &orchard_usb::Device| {
                            d.mode == orchard_usb::Mode::Normal
                                && self.only.as_ref().is_some_and(|only| only.ecid.is_some())
                                && watcher.ecid(d).is_none()
                        };
                        // With the device named (--ecid, --location) the flow never
                        // waits for other devices to go: it knows which one is its own,
                        // and everything of ours is addressed to it (its ECID, its port).
                        // What can't be addressed is guarded where it runs, not here:
                        // palera1n and checkra1n take the first device they find, so
                        // their starts check for a device they could take right before
                        // and while they run (chain::alone, access_checkra1n::start_ios).
                        // Refusing the whole flow instead stopped runs that were safe:
                        // a second phone in iOS held up a launch by the ibss route.
                        let target_named = self.only.is_some();
                        let mut unnamed: Vec<_> = unnamed
                            .into_iter()
                            .filter(|d| orchard_usb::apple_device(d) && !asked(d))
                            .collect();
                        // One piece of work on a device at a time: a device in
                        // DFU mode is taken before the flow hears of it, and one
                        // that other work holds is left to it.
                        // The guided run from recovery mode sends the device
                        // commands there: it is taken from then on too.
                        let run_at = flow.state.recovery().filter(|r| r.phase.running()).and_then(|r| watcher.location(&r.device.id)).map(str::to_owned);
                        let working_at = flow.state.working().and_then(|d| watcher.location(&d.id)).map(str::to_owned).or(run_at.clone());
                        let mut in_dfu: Vec<&str> = named.iter().filter(|d| d.mode == orchard_usb::Mode::Dfu).map(|d| d.location.as_str()).collect();
                        in_dfu.extend(run_at.as_deref().filter(|port| named.iter().any(|d| d.location == *port)));
                        let look = held.look(&in_dfu, working_at.as_deref());
                        // A device the flow took up as it found it running.
                        let adopted = working_at.as_deref().and_then(|port| held.adopt(port));
                        for problem in look.problems.iter().chain(adopted.iter()) {
                            self.observer.problem(problem);
                        }
                        let (named, taken): (Vec<_>, Vec<_>) = named
                            .into_iter()
                            .partition(|d| !(d.mode == orchard_usb::Mode::Dfu && look.in_use.iter().any(|(port, _)| *port == d.location)));
                        let in_use: Vec<(orchard_usb::Device, String)> = taken
                            .into_iter()
                            .map(|d| {
                                let holder = look.in_use.iter().find(|(port, _)| *port == d.location).map(|(_, who)| who.clone()).unwrap_or_default();
                                (d, holder)
                            })
                            .collect();
                        unnamed.extend(in_use.iter().map(|(d, _)| d.clone()));
                        // What the boot ROM says of a unit, for what an install
                        // remembers of it afterwards.
                        // (Recovery mode says it; DFU mode does not.)
                        for usb in named.iter() {
                            if let (Some(ecid), Some(serial)) = (usb.identity.ecid.as_deref(), usb.identity.serial_number.as_deref()) {
                                self.executor.note_serial_number(&crate::ecid_key(ecid), serial);
                            }
                        }
                        let seen_events = watcher.see(&catalog, &named);
                        for seen in &seen_events {
                            if let Event::Attached { device, mode: UsbMode::Normal } = seen {
                                if let Some(udid) = watcher.udid(&device.id) {
                                    self.udids.insert(device.id.clone(), udid);
                                }
                            }
                        }
                        // Other Apple devices besides the one being worked on:
                        // neither app goes on until they're gone.
                        {
                            let target = flow.state.device().map(|d| d.id.clone());
                            let mut others = if target.is_none() && !unnamed.is_empty() {
                                // Only devices that were not named are there.
                                listed_devices(&catalog, &watcher, &unnamed, None)
                            } else {
                                // The ones in the way, and the target with them:
                                // not the devices the rule leaves alone.
                                let mut shown = if target_named { Vec::new() } else { watcher.others(&devices, target.as_ref()) };
                                if !shown.is_empty() {
                                    shown.extend(devices.iter().filter(|d| target.as_ref().is_some_and(|t| watcher.is_target(d, t))).cloned());
                                }
                                listed_devices(&catalog, &watcher, &shown, flow.state.device())
                            };
                            // A device other work holds says so in place of its mode.
                            for (device, holder) in &in_use {
                                let name = listed_devices(&catalog, &watcher, std::slice::from_ref(device), None).pop().map(|o| o.name);
                                if let Some(other) = name.and_then(|name| others.iter_mut().find(|o| o.name == name && o.held_by.is_none())) {
                                    // "(pid 12: orchard load)": the program.
                                    let program = holder.trim_matches(|c| c == '(' || c == ')').split_once(": ").map_or("", |(_, program)| program);
                                    other.held_by = Some(program.to_owned());
                                }
                            }
                            if others != others_told {
                                others_told = others.clone();
                                flow = self.feed(flow, Event::Others(others));
                            }
                        }
                        let mut ready = Vec::new();
                        for event in seen_events {
                            match &event {
                                Event::Attached { device, mode: UsbMode::Normal | UsbMode::Recovery } => {
                                    pending.insert(device.id.clone(), (event.clone(), Instant::now()));
                                }
                                // Gone again before it counted: as if never seen.
                                Event::Detached { id } if pending.contains_key(id) => {
                                    pending.remove(id);
                                }
                                Event::Attached { device, .. } => {
                                    pending.remove(&device.id);
                                    ready.push(event);
                                }
                                _ => ready.push(event),
                            }
                        }
                        let due: Vec<_> = pending.iter().filter(|(_, (_, at))| at.elapsed() >= Duration::from_secs(1)).map(|(id, _)| id.clone()).collect();
                        for id in due {
                            ready.push(pending.remove(&id).unwrap().0);
                        }
                        for event in ready {
                            self.observer.usb(&event);
                            // The companion and the install system are the installer's; the
                            // launcher leaves them alone (an installer may be running too).
                            let installer = self.app == App::Installer;
                            if let (true, Event::Attached { device, mode: UsbMode::Normal }) = (installer, &event) {
                                let udid = watcher.normal_device(&device.id).and_then(|u| u.identity.udid.clone());
                                // The token of the helper that runs there: the
                                // helper app's on the route without DFU, else
                                // the overlay's.
                                let token = |udid: &str| match flow.helper() {
                                    Some(orchard_flow::Helper::Dopamine | orchard_flow::Helper::Amethyst) => crate::helper_app::token(&self.executor, udid),
                                    Some(orchard_flow::Helper::Checkra1n) => self.checkra1n.lock().expect("checkra1n").as_ref().map(|s| s.token.clone()),
                                    _ => self.executor.companion_token(),
                                };
                                if let Some((udid, token)) = udid.and_then(|udid| token(&udid).map(|token| (udid, token))) {
                                    let _ = self.companion_jobs.send(CompanionJob::Attach { udid, device: device.clone(), token });
                                }
                            }
                            if let (true, Event::Attached { device, mode: UsbMode::Install }) = (installer, &event) {
                                if let Some(usb) = watcher.install_system(&device.id) {
                                    let _ = self.jobs.send(Job::Open { usb: Box::new(usb.clone()), device: device.clone() });
                                }
                            }
                            flow = self.feed(flow, event);
                        }
                    }
                    Err(e) => {
                        self.observer.problem(&format!("usb: {e}"));
                        // Linux under root has no rule of its own to offer;
                        // every other host keeps asking as before.
                        if !cfg!(target_os = "linux") || usb_access::current_user_uses_usb_rule() {
                            flow = self.feed(flow, Event::UsbAccessDenied);
                        }
                    }
                }
            }
            // User input and work results, as they come; USB every half second.
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => flow = self.feed(flow, event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// Every Apple device on USB as the "more than one device" screen lists it:
/// its name where it can be told (the device being installed on, a board
/// the boot ROM names, the model iOS told), and what it runs.
fn listed_devices(
    catalog: &Catalog,
    watcher: &crate::Watcher,
    devices: &[orchard_usb::Device],
    target: Option<&orchard_flow::Device>,
) -> Vec<orchard_flow::Other> {
    // Whether a listed device is the one being installed on (orchard_usb::others).
    let is_target = |d: &orchard_usb::Device| target.is_some_and(|t| watcher.is_target(d, &t.id));
    devices
        .iter()
        .filter(|d| orchard_usb::apple_device(d))
        .map(|d| {
            let name = target.filter(|_| is_target(d)).map(|t| t.name.clone());
            let name = name
                .or_else(|| crate::identify(catalog, d).map(|s| s.device.name).filter(|n| !n.starts_with("Unknown")))
                .or_else(|| watcher.told_product(d).and_then(|p| catalog.board_for_product(&p).ok()).map(|b| b.display_name))
                .or_else(|| d.product.clone().filter(|p| !p.starts_with("Apple Mobile Device")))
                .unwrap_or_else(|| "Apple device".into());
            let mode = match d.mode {
                orchard_usb::Mode::Normal if name.starts_with("iPad") => "ipados",
                orchard_usb::Mode::Normal => "ios",
                mode => mode.as_str(),
            };
            orchard_flow::Other { name, mode: mode.into(), held_by: None }
        })
        .collect()
}

#[cfg(test)]
mod prepared_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    struct TestObserver;

    impl Observer for TestObserver {
        fn changed(&mut self, _flow: &Flow) {}
    }

    fn fixture() -> (tempfile::TempDir, Options, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let cache = root.path().join("cache");
        fs::create_dir_all(data.join("devices/test")).unwrap();
        fs::create_dir_all(data.join("chips")).unwrap();
        fs::create_dir_all(data.join("platforms")).unwrap();
        fs::write(
            data.join("devices/test/device.toml"),
            b"schema = 1\n[device]\nprofile = \"test\"\nname = \"Test Board\"\napple_products = [\"Test1,1\"]\n[match.dfu]\nchip = 0x8010\nboard = 0x18\n[boot]\nentries = [\"checkra1n\"]\n[support]\nstatus = \"supported\"\n",
        )
        .unwrap();
        fs::write(
            data.join("chips/t8010.toml"),
            b"cpid = 0x8010\nname = \"A10\"\nsoc = \"t8010\"\nstages = [\"iBSS\"]\nimage_format = \"im4p\"\n",
        )
        .unwrap();
        let asset = |name: &str| {
            format!(
                "url = \"https://example.invalid/{name}\"\nbytes = 10\nsha256 = \"{}\"\n",
                "0".repeat(64)
            )
        };
        let release = format!(
            "schema = 2\nkind = \"orchard.install\"\nname = \"Prepared Release\"\nversion = \"1\"\n[root]\n{}[root.map]\n{}[install_tools]\n{}[platforms.test]\nboards = [\"test\"]\n[platforms.test.layer]\n{}",
            asset("root"),
            asset("map"),
            asset("tools"),
            asset("layer")
        );
        let index = root.path().join("release.toml");
        fs::write(&index, release).unwrap();
        let mut options = Options::new(App::Installer);
        options.data = Some(data.clone());
        options.index = Some(format!("file://{}", index.display()));
        options.cache = cache.clone();
        (root, options, index, cache)
    }

    #[test]
    fn preparation_keeps_one_executor_channel_release_and_options() {
        let (_root, options, index, cache) = fixture();
        let expected_index = options.index.clone();
        let mut prepared = prepare(options).unwrap();
        let external = prepared.executor();
        assert_eq!(external.cache(), cache);
        assert_eq!(external.release().unwrap().name, "Prepared Release");
        fs::write(index, "changed after coordinator resolution").unwrap();
        external.events().send(Event::Started).unwrap();

        let state = prepared.take_state().unwrap();
        assert_eq!(state.options.index, expected_index);
        assert_eq!(state.options.cache, cache);
        assert_eq!(state.executor.cache(), cache);
        assert_eq!(state.executor.release().unwrap().name, "Prepared Release");
        assert!(matches!(
            state.receiver.recv_timeout(Duration::from_secs(1)),
            Ok(Event::Started)
        ));
    }

    #[test]
    fn prepared_state_can_be_consumed_once() {
        let (_root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        drop(prepared.take_state().unwrap());
        let error = match prepared.take_state() {
            Ok(_) => panic!("a prepared driver started twice"),
            Err(error) => error,
        };
        assert_eq!(error.code, Code::Refused);
    }

    #[test]
    fn install_guard_can_be_attached_once_before_start() {
        let (_root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        let guard = InstallGuard::pending_for_test();
        prepared.set_install_guard(guard.clone()).unwrap();
        assert!(prepared
            .state
            .as_ref()
            .unwrap()
            .options
            .install_guard
            .is_some());
        assert_eq!(
            prepared.set_install_guard(guard.clone()).unwrap_err().code,
            Code::Refused
        );
        drop(prepared.take_state().unwrap());
        assert_eq!(
            prepared.set_install_guard(guard).unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn prepared_driver_opens_its_catalog_from_the_later_frozen_root() {
        let (root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        let executor = prepared.executor();
        let run = root.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = executor.freeze_board_data(&run).unwrap();

        let state = prepared.take_state().unwrap();
        let catalog = open_prepared_catalog(&state.executor).unwrap();
        assert_eq!(catalog.root(), snapshot.root());
        assert_eq!(catalog.board("test").unwrap().display_name, "Test Board");
    }

    #[test]
    fn ordinary_prepared_start_uses_its_selected_path_catalog() {
        let (_root, options, _index, _cache) = fixture();
        let prepared = prepare(options).unwrap();
        let state = prepared.state.as_ref().unwrap();
        let catalog = authenticate_prepared_catalog(&state.executor, None).unwrap();
        assert_eq!(catalog.board("test").unwrap().display_name, "Test Board");
    }

    #[test]
    fn matching_durable_board_data_binding_passes_the_prepared_start_gate() {
        let (root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        let executor = prepared.executor();
        let run = root.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = executor.freeze_board_data(&run).unwrap();
        let board_data = crate::external_resize::journal::BoardDataBinding::from(
            snapshot.receipt(),
        );
        let binding = crate::external_resize::journal::test_run_binding(board_data);
        let store = crate::external_resize::journal::Store::create(
            &run.join("journal"),
            binding,
        )
        .unwrap();
        prepared
            .set_install_guard(InstallGuard::board_data_store_for_test(store))
            .unwrap();

        let state = prepared.state.as_ref().unwrap();
        let catalog = authenticate_prepared_catalog(
            &state.executor,
            state.options.install_guard.as_ref(),
        )
        .unwrap();
        assert_eq!(catalog.board("test").unwrap().display_name, "Test Board");
    }

    #[test]
    fn guarded_workers_keep_authenticated_bytes_after_path_replacement() {
        let (root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        let executor = prepared.executor();
        let run = root.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = executor.freeze_board_data(&run).unwrap();
        let guard = InstallGuard::pending_for_board_data_test(snapshot.receipt());
        prepared.set_install_guard(guard).unwrap();
        let state = prepared.state.as_ref().unwrap();
        let catalog = authenticate_prepared_catalog(
            &state.executor,
            state.options.install_guard.as_ref(),
        )
        .unwrap();

        let member = snapshot.root().join("devices/test/device.toml");
        let replacement = member.with_extension("replacement");
        fs::write(
            &replacement,
            b"schema = 1\n[device]\nprofile = \"test\"\nname = \"Altered\"\napple_products = [\"Test1,1\"]\n[match.dfu]\nchip = 0x8010\nboard = 0x18\n[boot]\nentries = [\"checkra1n\"]\n[support]\nstatus = \"supported\"\n",
        )
        .unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&replacement, &member).unwrap();

        assert_eq!(catalog.board("test").unwrap().display_name, "Test Board");
        assert_eq!(executor.catalog().unwrap().board("test").unwrap().display_name, "Test Board");
        assert_eq!(
            require_start_board_data(
                &state.executor,
                state.options.install_guard.as_ref(),
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn prepared_driver_refuses_frozen_data_drift_before_jobs_start() {
        let (root, options, _index, _cache) = fixture();
        let prepared = prepare(options).unwrap();
        let executor = prepared.executor();
        let run = root.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = executor.freeze_board_data(&run).unwrap();
        fs::write(snapshot.root().join("devices/test/device.toml"), b"changed").unwrap();

        let error = match prepared.start(TestObserver) {
            Ok(_) => panic!("a prepared driver started with changed board data"),
            Err(error) => error,
        };
        assert_eq!(error.code, Code::DeviceChanged);
    }

    #[test]
    fn guarded_start_requires_a_frozen_board_data_snapshot() {
        let (_root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        prepared
            .set_install_guard(InstallGuard::pending_for_test())
            .unwrap();

        let error = match prepared.start(TestObserver) {
            Ok(_) => panic!("a guarded driver started without frozen board data"),
            Err(error) => error,
        };
        assert_eq!(error.code, Code::NotFound);
    }

    #[test]
    fn guarded_start_rejects_another_valid_board_data_receipt() {
        let (root, options, _index, _cache) = fixture();
        let mut prepared = prepare(options).unwrap();
        let executor = prepared.executor();
        let run = root.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        executor.freeze_board_data(&run).unwrap();
        prepared
            .set_install_guard(InstallGuard::pending_for_test())
            .unwrap();

        let error = match prepared.start(TestObserver) {
            Ok(_) => panic!("a guarded driver started with swapped board data"),
            Err(error) => error,
        };
        assert_eq!(error.code, Code::DeviceChanged);
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use crate::external_resize::journal::{ContentReceipt, MemberReceipt};
    use std::fs;

    fn device(board: &str) -> orchard_flow::Device {
        orchard_flow::Device {
            id: orchard_flow::DeviceId("1".into()),
            board: board.into(),
            name: "iPad".into(),
            model: orchard_flow::Model::IpadHome,
            sequence: orchard_flow::Sequence::HomePower,
            support: orchard_flow::Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: Default::default(),
        }
    }

    fn retained_route() -> LinuxRouteBinding {
        let content = |url: &str, fill: char| ContentReceipt {
            url: url.into(),
            bytes: 1,
            sha256: fill.to_string().repeat(64),
        };
        let member = |path: &str, fill: char| MemberReceipt {
            path: path.into(),
            bytes: 1,
            mode: 0o644,
            sha256: fill.to_string().repeat(64),
        };
        LinuxRouteBinding {
            name: "p105-resize-linux".into(),
            orchard_repository: "OrchardLinux/orchard".into(),
            orchard_revision: "1".repeat(40),
            index: content("index", 'a'),
            release: content("release", 'b'),
            platform_layer: content("platform", 'c'),
            install_tools: content("tools", 'd'),
            m1n1: content("m1n1", 'e'),
            m1n1_revision: "2".repeat(40),
            m1n1_source_key: "f".repeat(64),
            devicetree: member("boot/p105.dtb", '3'),
            storage_fence: member("install/storage-fence", '4'),
            authorized_keys: member("install/authorized_keys", '5'),
            authorized_key_blob_sha256: "6".repeat(64),
            boot_payload_sha256: "7".repeat(64),
        }
    }

    fn launch_receipt() -> orchard_flow::LaunchReceipt {
        orchard_flow::LaunchReceipt {
            board: "p105".into(),
            unit: "001122aabbcc".into(),
            installed_location: "0x2110000".into(),
            installed_product: Some("Orchard Linux".into()),
            ready_path: "/run/omarchy-session/ready.json".into(),
            boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
            kernel_boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
            ready_boot_id: "12345678-1234-4abc-8def-123456789abc".into(),
            ready_sha256: "af1cb028ededf9b44f53504733ed65055b0c4d6de29bf09e2b3f99c08073d840".into(),
            ready_size: 110,
            ready_raw_base64: "eyJib290X2lkIjoiMTIzNDU2NzgtMTIzNC00YWJjLThkZWYtMTIzNDU2Nzg5YWJjIiwic2hlbGxfcGlkIjozMjEsIndheWxhbmRfc29ja2V0IjoiL3J1bi91c2VyLzEwMDAvd2F5bGFuZC0xIn0=".into(),
            shell_pid: 321,
            shell_uid: 1000,
            wayland_socket: "/run/user/1000/wayland-1".into(),
            wayland_socket_uid: 1000,
            bls_entry: "omarchy-a".into(),
            sftl_map_runs: 42,
            linux_bytes: 100,
            initrd_bytes: 200,
            devicetree_bytes: 300,
            bls_entry_path: "/loader/entries/omarchy-a.conf".into(),
            kernel_command_line: "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw".into(),
            chosen: [
                ("orchard,m1n1-bls-entry".into(), "omarchy-a".into()),
                ("orchard,m1n1-sftl-map-runs".into(), "42".into()),
                ("orchard,m1n1-linux-bytes".into(), "100".into()),
                ("orchard,m1n1-initrd-bytes".into(), "200".into()),
                ("orchard,m1n1-devicetree-bytes".into(), "300".into()),
                ("orchard,m1n1-bls-entry-path".into(), "/loader/entries/omarchy-a.conf".into()),
                ("orchard,m1n1-kernel-command-line".into(), "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw".into()),
            ]
            .into(),
            root_device: "/dev/applesftl0p3".into(),
            root_filesystem: "ext4".into(),
            root_filesystem_uuid: "22222222-2222-4222-8222-222222222222".into(),
            boot_device: "/dev/applesftl0p4".into(),
            boot_filesystem: "vfat".into(),
            boot_partuuid: "33333333-3333-4333-8333-333333333333".into(),
            loader_release: "retained:1111111111111111111111111111111111111111".into(),
            m1n1_revision: "2".repeat(40),
            m1n1_source_key: "d".repeat(64),
            m1n1_artifact_sha256: "a".repeat(64),
            autoboot_macho_sha256: "b".repeat(64),
            final_img3_sha256: "e".repeat(64),
            proxy_opened: false,
        }
    }

    fn executor(
        board: &str,
        architecture: &str,
        image_format: &str,
        route: Option<&str>,
    ) -> (tempfile::TempDir, Executor) {
        let root = tempfile::tempdir().unwrap();
        let device_dir = root.path().join("devices").join(board);
        fs::create_dir_all(&device_dir).unwrap();
        fs::create_dir_all(root.path().join("chips")).unwrap();
        fs::write(
            device_dir.join("device.toml"),
            "[device]\nname = \"Test iPad\"\n[match.dfu]\nchip = 1\nboard = 1\n",
        )
        .unwrap();
        fs::write(
            root.path().join("chips/test.toml"),
            format!(
                "cpid = 1\nname = \"Test\"\nsoc = \"test\"\narchitecture = {architecture:?}\nimage_format = {image_format:?}\n"
            ),
        )
        .unwrap();
        if let Some(route) = route {
            fs::write(
                root.path().join("routes.toml"),
                format!(
                    "schema = 1\n[boot.{route}]\nends = \"m1n1\"\nfits = [{{ chips = [\"test\"] }}]\nsource = \"test\"\n"
                ),
            )
            .unwrap();
        }
        let (events, _) = mpsc::channel();
        let executor = Executor::new(Some(root.path()), &root.path().join("cache"), events);
        (root, executor)
    }

    #[test]
    fn plain_arm64_launch_still_lists_through_the_proxy() {
        let (_root, executor) = executor("n51", "arm64", "im4p", Some("palera1n"));
        let capability = autonomous_capability(&executor, "n51").unwrap();
        assert!(!capability);
        assert!(matches!(
            launcher_job(
                App::Launcher,
                true,
                false,
                || Ok(capability),
                || Ok(None),
                device("n51")
            )
            .unwrap(),
            crate::launcher::Job::List(_)
        ));
    }

    #[test]
    fn qualified_arm_ibss_launch_is_autonomous_until_entry_selection() {
        let (_root, executor) = executor("p105", "arm", "img3", Some("ibss"));
        assert!(matches!(
            launcher_job(
                App::Launcher,
                true,
                false,
                || autonomous_capability(&executor, "p105").map_err(|error| error.to_string()),
                || Ok(None),
                device("p105")
            )
            .unwrap(),
            crate::launcher::Job::Autonomous { retained: None, .. }
        ));
        assert!(matches!(
            launcher_job(
                App::Launcher,
                true,
                true,
                || panic!("explicit selection must not resolve autonomous capability"),
                || panic!("explicit selection must not read a retained route"),
                device("p105")
            )
            .unwrap(),
            crate::launcher::Job::List(_)
        ));
    }

    #[test]
    fn guarded_autonomous_job_carries_the_exact_retained_route() {
        let (_root, executor) = executor("p105", "arm", "img3", Some("ibss"));
        let retained = retained_route();
        let job = launcher_job(
            App::Installer,
            true,
            false,
            || autonomous_capability(&executor, "p105").map_err(|error| error.to_string()),
            || Ok(Some(retained.clone())),
            device("p105"),
        )
        .unwrap();
        let crate::launcher::Job::Autonomous {
            retained: Some(observed),
            ..
        } = job
        else {
            panic!("guarded install must retain its exact Linux route")
        };
        assert_eq!(observed, retained);
    }

    #[test]
    fn arm_capability_errors_fail_closed_before_the_proxy() {
        let (_root, route_executor) = executor("p105", "arm", "img3", None);
        let error = launcher_job(
            App::Launcher,
            true,
            false,
            || {
                autonomous_capability(&route_executor, "p105")
                    .map_err(|error| error.to_string())
            },
            || Ok(None),
            device("p105"),
        )
        .unwrap_err();
        assert!(error.contains("requires ibss"), "{error}");

        let (root, executor) = executor("p105", "arm", "img3", Some("ibss"));
        fs::remove_file(root.path().join("chips/test.toml")).unwrap();
        let error = launcher_job(
            App::Launcher,
            true,
            false,
            || autonomous_capability(&executor, "p105").map_err(|error| error.to_string()),
            || Ok(None),
            device("p105"),
        )
        .unwrap_err();
        assert!(error.contains("no chip"), "{error}");
    }

    #[test]
    fn post_install_launch_refuses_arm64_instead_of_opening_the_proxy() {
        let (_root, executor) = executor("n51", "arm64", "im4p", Some("palera1n"));
        let error = launcher_job(
            App::Installer,
            true,
            false,
            || autonomous_capability(&executor, "n51").map_err(|error| error.to_string()),
            || Ok(None),
            device("n51"),
        )
        .unwrap_err();
        assert!(error.contains("does not support post-install autonomous launch"), "{error}");
    }

    #[test]
    fn guarded_starting_launch_returns_before_the_flow_step() {
        let flow = Flow::new();
        let blocked = gate_guarded_launch(
            &flow,
            Event::LaunchInstalled,
            || {
                Err(orchard_cache::Error::new(
                    orchard_cache::Code::Refused,
                    "the install journal is incomplete",
                ))
            },
            |_| panic!("pre-launch events do not persist a receipt"),
        )
        .unwrap_err();
        assert!(blocked.contains("incomplete"), "{blocked}");
        assert_eq!(
            gate_guarded_launch(
                &flow,
                Event::LaunchInstalled,
                || Ok(()),
                |_| panic!("pre-launch events do not persist a receipt")
            )
            .unwrap(),
            Event::LaunchInstalled
        );
        assert_eq!(
            gate_guarded_launch(
                &flow,
                Event::Continue,
                || panic!("other events do not inspect the journal"),
                |_| panic!("other events do not persist a receipt")
            )
            .unwrap(),
            Event::Continue
        );
    }

    #[test]
    fn autonomous_event_is_accepted_only_after_receipt_persistence() {
        let receipt = launch_receipt();
        let mut flow = Flow::new();
        flow.state = orchard_flow::State::Launching {
            device: device("p105"),
        };
        let failure = gate_guarded_launch(
            &flow,
            Event::AutonomousStarted(receipt.clone()),
            || panic!("post-launch events do not reopen the install gate"),
            |_| {
                Err(orchard_cache::Error::new(
                    orchard_cache::Code::Io,
                    "simulated autonomous receipt persistence failure",
                ))
            },
        )
        .unwrap_err();
        assert!(failure.contains("persistence failure"), "{failure}");

        let mut persisted = false;
        let accepted = gate_guarded_launch(
            &flow,
            Event::AutonomousStarted(receipt.clone()),
            || panic!("post-launch events do not reopen the install gate"),
            |observed| {
                assert_eq!(observed, &receipt);
                persisted = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(persisted);
        assert_eq!(accepted, Event::AutonomousStarted(receipt));
    }

    #[test]
    fn autonomous_event_outside_launching_does_not_publish_evidence() {
        let receipt = launch_receipt();
        let event = gate_guarded_launch(
            &Flow::new(),
            Event::AutonomousStarted(receipt.clone()),
            || panic!("post-launch events do not reopen the install gate"),
            |_| panic!("an event the flow will ignore must not publish evidence"),
        )
        .unwrap();
        assert_eq!(event, Event::AutonomousStarted(receipt));
    }
}
