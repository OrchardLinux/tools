//! Runs the flow: polls USB, steps the flow with every event, carries out
//! its effects and sends timeouts (it keeps no state across launches). The headless runner
//! and the graphical app both drive the installer through this; they differ
//! only in how they show the flow ([`Observer`]) and where user input comes
//! from (events sent to [`Handle::events`]).
use crate::companion::{self, Job as CompanionJob};
use crate::exec::Executor;
use crate::install::{self as installing, Job};
use crate::{records, usb_access, Watcher};
use orchard_boards::catalog::Catalog;
use orchard_cache::Result;
use orchard_flow::{step, App, Effect, Event, Flow, UsbMode};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// How long udev may take to start usbmuxd for a device running iOS.
const MUXD_GRACE: Duration = Duration::from_secs(5);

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
    /// The release index (a URL or file; development, tests).
    pub index: Option<String>,
    /// The one app (the window): Found asks Install or Start a system, and
    /// the system is chosen from orchard's list in the flow.
    pub one_app: bool,
    /// The system of orchard's list to install (`--system`): the one app
    /// lists only it; the terminal installs it.
    pub system: Option<String>,
    /// The terminal asks which system to install, in the flow
    /// (`Flow::asks_system`); with `system` named too, only its version.
    pub asks_system: bool,
    /// Its channel (`--channel`); None: the system's first.
    pub channel: Option<orchard_flow::Channel>,
    /// The orchard was given (ORCHARD_VERSION, --orchard): a channel's own
    /// orchard doesn't replace it.
    pub orchard_pinned: bool,
    /// A local release build instead of the published one.
    pub local: Option<PathBuf>,
    /// A companion directory instead of the built-in one (development).
    pub companion: Option<PathBuf>,
    /// A Pongo to use instead of the release's (testing a build).
    pub pongo: Option<PathBuf>,
    /// An m1n1 for the launcher to start instead of the published one.
    pub m1n1: Option<PathBuf>,
    /// A platform whose layer is a file on this computer, installed in
    /// place of the release's own (a kernel built here).
    pub platform: Option<orchard_boards::release::Platform>,
    /// Install tools made here, installed in place of the chosen Orchard's
    /// on boards of their root architecture (`true`: the 32-bit one).
    pub install_tools: Option<(bool, orchard_boards::release::Receipt)>,
    /// Install into this disk file instead of the device's storage (`--disk`).
    pub disk_file: Option<crate::disk_file::DiskFile>,
    /// The disk file the Storage question's answer installs into
    /// (`Effect::UseDiskFile`): how a taken name is settled, and who answers.
    /// None: a new file beside any that is there.
    pub disk_offer: Option<crate::disk_file::DiskFile>,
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
    /// The flow's options from its first step, before a `SetOptions` event.
    pub flow_options: orchard_flow::Options,
    pub cache: PathBuf,
    /// The ramdisk access route's programs from a folder, in place of the
    /// companion's (`--ramdisk-files`, crate::ramdisk_access).
    pub ramdisk_files: Option<PathBuf>,
    /// How long the ramdisk route's ramdisk may take to answer on USB
    /// after it was sent (`orchard resize --timeout`); [`RAMDISK_START`]
    /// where none is given.
    pub ramdisk_start: Duration,
    /// A file that gets the token of the ramdisk this run starts, readable
    /// by this user only: `orchard ramdisk-shell` finds the boot's token
    /// there (`orchard resize --ramdisk`). None: kept per device alone.
    pub ramdisk_token: Option<PathBuf>,
}

/// How long the ramdisk route's ramdisk may take to answer on USB.
pub const RAMDISK_START: Duration = Duration::from_secs(300);

impl Options {
    pub fn new(app: App) -> Options {
        Options {
            app,
            data: None,
            index: None,
            one_app: false,
            system: None,
            asks_system: false,
            channel: None,
            orchard_pinned: false,
            local: None,
            companion: None,
            // `install --pongo`, as `run --pongo`.
            pongo: std::env::var_os("ORCHARD_PONGO").map(PathBuf::from),
            // `install --ramdisk-files`.
            ramdisk_files: std::env::var_os("ORCHARD_RAMDISK_FILES").map(PathBuf::from),
            ramdisk_start: RAMDISK_START,
            ramdisk_token: None,
            boot: None,
            m1n1: None,
            platform: None,
            install_tools: None,
            disk_file: None,
            disk_offer: None,
            only: None,
            fetch: true,
            live: false,
            flow_options: orchard_flow::Options::default(),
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
        if let Some((arm, tools)) = &self.install_tools {
            executor = executor.with_install_tools(*arm, tools.clone());
        }
        if let Some(disk) = &self.disk_file {
            executor = executor.with_disk_file(disk.clone());
        }
        executor.set_orchard(&self.flow_options.orchard);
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
    /// A terminal install failure for which this front end only watches for iOS.
    fn await_ios<'a>(&self, _state: &'a orchard_flow::State) -> Option<&'a orchard_flow::Device> { None }
    /// Each effect, before it is carried out.
    fn effect(&mut self, _effect: &Effect) {}
    /// Each USB event, before the flow sees it.
    fn usb(&mut self, _event: &Event) {}
    /// The system chosen (or named) from orchard's list: its name and
    /// wordmark for the window.
    fn system(&mut self, _system: &crate::distributions::Distribution) {}
    /// Something that went wrong outside the flow (USB access).
    fn problem(&mut self, message: &str) {
        orchard_cache::note!("{message}");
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
    launcher: Option<Sender<crate::launcher::Job>>,
    /// Asks the driver's thread to end, and whether it has.
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ended: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// A driver that ends with this value: it no longer watches USB, and what
/// it held (the device's lock, the install system's session) is free for
/// what comes next in the same run.
pub struct Running(pub Handle);

impl std::ops::Deref for Running {
    type Target = Handle;
    fn deref(&self) -> &Handle {
        &self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl Handle {
    /// Ends the driver's thread; returns once it is over (or after 5 s).
    pub fn stop(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        self.stop.store(true, SeqCst);
        let until = Instant::now() + Duration::from_secs(5);
        while !self.ended.load(SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The launcher ends without starting an entry: a device that m1n1 holds
    /// with its entries listed restarts into its own system instead of
    /// waiting in the proxy. Returns once the restart is out (or after 10 s).
    pub fn leave_m1n1(&self) {
        let Some(jobs) = &self.launcher else { return };
        let (done, out) = mpsc::channel();
        if jobs.send(crate::launcher::Job::Leave(done)).is_ok() {
            let _ = out.recv_timeout(std::time::Duration::from_secs(10));
        }
    }
}

/// Starts the demo script instead of the driver: no USB, no work, no device
/// (see demo.rs). Its handle has an executor only for the release's name.
/// In development builds only: a release carries no demo.
/// The stack of a thread that steps the flow. The step function's frame is
/// some 700 KB in a development build (the flow is moved in each of its
/// arms), and steps taken from within a step nest: the flow's tests need
/// 1.5 MB of a thread's default 2 MB. A main thread's 8 MB, which the
/// window steps on, leaves room for the flow to grow.
pub const STEP_STACK: usize = 8 << 20;

/// Starts a thread that steps the flow (the driver, the demo's script).
fn stepper(name: &str, run: impl FnOnce() + Send + 'static) -> Result<()> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .stack_size(STEP_STACK)
        .spawn(run)
        .map(drop)
        .map_err(|e| orchard_cache::Error::new(orchard_cache::Code::Io, format!("the installer's thread couldn't start: {e}")))
}

#[cfg(not(debug_assertions))]
pub fn start_demo(_options: Options, _observer: impl Observer) -> Result<Handle> {
    Err(orchard_cache::Error::new(orchard_cache::Code::Unsupported, "the demo is only in development builds"))
}

#[cfg(debug_assertions)]
pub fn start_demo(options: Options, observer: impl Observer) -> Result<Handle> {
    // Before anything else: a demo touches no device and no network.
    crate::demo::seal();
    let (tx, rx) = mpsc::channel();
    let executor = options.executor(tx.clone())?;
    // What a program reads from it (the release) is the demo's own.
    #[cfg(debug_assertions)]
    executor.play_demo();
    // The terminal's system, chosen from the demo's list: its release is
    // the one the terminal reads (as `start` takes it from orchard's list).
    let mut observer = observer;
    if let (false, Some(id), true) = (options.one_app, &options.system, executor.index().is_empty()) {
        let listed = crate::demo::systems();
        let found = take_system(&executor, &listed, id, options.channel)?;
        orchard_flow::set_system_name(&found.system.name);
        observer.system(found);
    }
    // Its script touches nothing that would have to end.
    let handle = Handle { events: tx.clone(), executor, launcher: None, stop: Default::default(), ended: std::sync::Arc::new(true.into()) };
    let (app, one_app, system, given) = (options.app, options.one_app, options.system.clone(), options.flow_options.clone());
    let (asks_system, channel) = (options.asks_system, options.channel);
    stepper("orchard-demo", move || crate::demo::run(app, one_app, system, asks_system, channel, given, observer, rx, tx))?;
    Ok(handle)
}

/// The executor of a run that starts later with these options: its release
/// is the one that run installs. `listed`: orchard's list of systems.
pub fn executor_for(options: &Options, listed: &[crate::distributions::Distribution]) -> Result<Executor> {
    let (events, _) = mpsc::channel();
    let executor = options.executor(events)?;
    if let Some(id) = &options.system {
        let found = take_system(&executor, listed, id, options.channel)?;
        if !options.orchard_pinned {
            executor.set_orchard(&found.system.orchard_of(found.system.pick(options.channel)));
        }
    }
    Ok(executor)
}

/// The system `id` of `listed`, in `channel` (its default where None), as
/// the release `executor` installs from now on.
fn take_system<'a>(executor: &Executor, listed: &'a [crate::distributions::Distribution], id: &str, channel: Option<orchard_flow::Channel>) -> Result<&'a crate::distributions::Distribution> {
    let found = crate::distributions::find(listed, id).ok_or_else(|| {
        let known: Vec<&str> = listed.iter().map(|d| d.system.id.as_str()).collect();
        orchard_cache::Error::new(orchard_cache::Code::NotFound, format!("orchard lists no system {id} (it lists {})", known.join(", ")))
    })?;
    let picked = found.system.pick(channel);
    if channel.is_some_and(|c| found.system.named(c).is_none()) {
        return Err(orchard_cache::Error::new(orchard_cache::Code::NotFound, format!("{} has no {} channel", found.system.name, channel.unwrap_or_default().name())));
    }
    executor.set_system(&found.repository, found.tags.as_deref(), picked);
    Ok(found)
}

/// Starts the driver on its own thread. Fails before starting when the
/// board data can't be had (no `--data`, no network and nothing cached).
/// It never waits for orchard's list of systems: the flow asks for it
/// (`Effect::FetchSystems`), and a system the program named is taken as
/// the list comes in.
pub fn start(options: Options, observer: impl Observer) -> Result<Handle> {
    crate::flags::log_active();
    let (tx, rx) = mpsc::channel();
    let executor = options.executor(tx.clone())?;
    let flow_options = options.flow_options.clone();
    start_on(options, flow_options, observer, executor, Vec::new(), tx, rx)
}

/// [`start`] for a program that reads the release of the system it named
/// from the handle's executor as soon as this returns (the terminal's
/// install until it draws the flow's own "Choose a system"): orchard's
/// list is read first, and fails the start where it can't be read or
/// doesn't have the system. The flow is given the same list at once.
pub fn start_named(options: Options, observer: impl Observer) -> Result<Handle> {
    crate::flags::log_active();
    let (tx, rx) = mpsc::channel();
    let executor = options.executor(tx.clone())?;
    let mut observer = observer;
    let mut listed = Vec::new();
    let mut flow_options = options.flow_options.clone();
    if let (false, Some(id)) = (options.one_app, &options.system) {
        listed = crate::distributions::fetch(&executor)?;
        let found = take_system(&executor, &listed, id, options.channel)?;
        // The channel's orchard, unless one was given.
        if !options.orchard_pinned {
            flow_options.orchard = found.system.orchard_of(found.system.pick(options.channel));
            executor.set_orchard(&flow_options.orchard);
        }
        orchard_flow::set_system_name(&found.system.name);
        observer.system(found);
    }
    start_on(options, flow_options, observer, executor, listed, tx, rx)
}

/// `flow_options`: the flow's options as it starts. `listed`: orchard's
/// list where it was read already.
fn start_on(options: Options, flow_options: orchard_flow::Options, observer: impl Observer, executor: Executor, listed: Vec<crate::distributions::Distribution>, tx: Sender<Event>, rx: Receiver<Event>) -> Result<Handle> {
    let catalog = Catalog::open(&executor.data()?)?;
    executor.check_boot()?;
    let launcher_jobs = crate::launcher::spawn(executor.clone(), tx.clone());
    let handle = Handle { events: tx.clone(), executor: executor.clone(), launcher: Some(launcher_jobs.clone()), stop: Default::default(), ended: Default::default() };
    let (stop, ended) = (handle.stop.clone(), handle.ended.clone());
    let driver = Driver {
        app: options.app,
        one_app: options.one_app,
        only_system: options.system.clone(),
        asks_system: options.asks_system,
        channel: options.channel,
        listed: !listed.is_empty(),
        distributions: std::sync::Arc::new(std::sync::Mutex::new(listed)),
        fetch: options.fetch,
        live: options.live,
        only: options.only.clone(),
        jobs: installing::spawn(executor.clone(), tx.clone()),
        launcher_jobs,
        companion_jobs: companion::spawn(tx.clone(), options.cache.join("logs")),
        udids: Default::default(),
        told: Default::default(),
        ramdisks: Default::default(),
        ramdisk_files: options.ramdisk_files.clone(),
        ramdisk_start: options.ramdisk_start,
        ramdisk_token: options.ramdisk_token.clone(),
        linux_at: Default::default(),
        cache: options.cache.clone(),
        app_options: flow_options,
        given_up: crate::silent::GivenUp::default(),
        approval: None,
        split_approval: None,
        orchard_pinned: options.orchard_pinned,
        login: Default::default(),
        checkra1n: Default::default(),
        held: Default::default(),
        ports: Default::default(),
        install_systems: Default::default(),
        disk_offer: options.disk_offer.clone(),
        executor,
        events: tx,
        observer,
    };
    stepper("orchard-driver", move || {
        driver.run(catalog, rx, &stop);
        ended.store(true, std::sync::atomic::Ordering::SeqCst);
    })?;
    Ok(handle)
}

/// The secrets an effect carries (the Apple ID, its password and code,
/// iOS's root password, the account's password and PIN) never reach the run
/// log from here on: before the effect is logged or carried out.
fn hide_secrets(effect: &Effect) {
    let secrets: Vec<&str> = match effect {
        Effect::SignIn { apple_id, password } => vec![apple_id.expose(), password.expose()],
        Effect::SubmitCode(code) => vec![code.expose()],
        Effect::EnterKdfu { password: Some(password), .. } => vec![password.expose()],
        Effect::RestartLinuxWithPassword { password, .. } => vec![password.expose()],
        Effect::StartInstall(account) => vec![&account.password, &account.pin],
        _ => Vec::new(),
    };
    for secret in secrets {
        orchard_cache::runlog::secret(secret);
    }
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
                    orchard_cache::note!("{} lockdown: restart into recovery mode sent", crate::install::stamp());
                    return;
                }
                // Off USB: it has left iOS.
                Err(e) if e.code == orchard_cache::Code::NotFound => return,
                Err(e) => {
                    orchard_cache::note!("{} lockdown: restart into recovery mode: {e}", crate::install::stamp());
                    if !std::mem::replace(&mut told, true) {
                        let _ = events.send(Event::RecoveryFailed(e.to_string()));
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

/// Restarts a device running Orchard Linux into recovery mode, on a thread
/// of its own: iBoot's auto-boot off, then a restart. Why it didn't go
/// comes back as Event::RecoveryFailed, and nothing on the device changed.
/// `asks`: the program asks for the password the system wants first
/// (`Options::asks_linux_password`): that comes back as
/// Event::LinuxNeedsPassword, `password` is the answer, and a system that
/// refuses this computer altogether as Event::LinuxRefused.
fn restart_linux(cache: std::path::PathBuf, location: Option<String>, asks: bool, password: Option<orchard_flow::Secret>, events: Sender<Event>) {
    use orchard_flow::LinuxRefusal;
    std::thread::spawn(move || {
        let Some(location) = location else {
            let _ = events.send(Event::RecoveryFailed("where the device is on USB is not known".into()));
            return;
        };
        let device = orchard_device::select::Selector { location: Some(location), ..Default::default() };
        let said = |what: &str, e: &orchard_cache::Error| orchard_cache::note!("{} linux: {what}: {e}", crate::install::stamp());
        if !asks {
            match orchard_remote::recovery::restart_into_recovery(&cache, &device) {
                Ok(()) => {
                    orchard_cache::note!("{} linux: auto-boot off, restarting into recovery mode", crate::install::stamp());
                    let _ = events.send(Event::LinuxRestartSent);
                }
                Err(e) => {
                    said("restart into recovery mode", &e);
                    let _ = events.send(Event::RecoveryFailed(e.to_string()));
                }
            }
            return;
        }
        let refused = |refusal: LinuxRefusal, what: &str, e: orchard_cache::Error| {
            said(what, &e);
            let _ = events.send(Event::LinuxRefused(refusal, e.to_string()));
        };
        let mut restart = match orchard_remote::recovery::Restart::reach(&cache, &device) {
            Ok(restart) => restart,
            // No key of this computer's gets in: the buttons do it. It
            // doesn't answer: that can be tried again.
            Err(e) if e.to_string().contains("Permission denied") => return refused(LinuxRefusal::SignIn, "sign-in", e),
            Err(e) => {
                said("reaching it", &e);
                let _ = events.send(Event::RecoveryFailed(e.to_string()));
                return;
            }
        };
        match password {
            None => match restart.needs_password() {
                Ok(false) => {}
                Ok(true) => {
                    let _ = events.send(Event::LinuxNeedsPassword { user: restart.user() });
                    return;
                }
                Err(e) => return refused(LinuxRefusal::NotAllowed, "sudo", e),
            },
            Some(password) => match restart.unlock(password.expose()) {
                Ok(true) => {}
                Ok(false) => {
                    let _ = events.send(Event::LinuxPasswordRefused);
                    return;
                }
                Err(e) => return refused(LinuxRefusal::NotAllowed, "sudo", e),
            },
        }
        match restart.go() {
            // Sent and taken: from here it has its time to leave USB.
            Ok(()) => {
                orchard_cache::note!("{} linux: auto-boot off, restarting into recovery mode", crate::install::stamp());
                let _ = events.send(Event::LinuxRestartSent);
            }
            Err(e) => refused(LinuxRefusal::Restart, "restart into recovery mode", e),
        }
    });
}

struct Driver<O: Observer> {
    app: App,
    one_app: bool,
    orchard_pinned: bool,
    only_system: Option<String>,
    asks_system: bool,
    channel: Option<orchard_flow::Channel>,
    /// orchard's list was read before the driver started (`start_named`):
    /// the flow gets it as it asks, without a second read.
    listed: bool,
    /// orchard's list of systems, once read.
    distributions: std::sync::Arc<std::sync::Mutex<Vec<crate::distributions::Distribution>>>,
    fetch: bool,
    live: bool,
    only: Option<crate::Only>,
    executor: Executor,
    events: Sender<Event>,
    jobs: Sender<Job>,
    launcher_jobs: Sender<crate::launcher::Job>,
    companion_jobs: Sender<CompanionJob>,
    /// The UDID each device had while it ran iOS, for what is asked of it there.
    udids: std::collections::BTreeMap<orchard_flow::DeviceId, String>,
    /// What each device running iOS said of itself (lockdown), by UDID: the
    /// ramdisk route takes the restore firmware of that iOS.
    told: std::collections::BTreeMap<String, crate::lockdown::Answers>,
    /// The devices that are in our ramdisk now, with their UDID there (it
    /// is not the one iOS has).
    ramdisks: std::collections::BTreeMap<orchard_flow::DeviceId, String>,
    ramdisk_files: Option<PathBuf>,
    ramdisk_start: Duration,
    ramdisk_token: Option<PathBuf>,
    /// The USB location of each device seen running Orchard Linux, to reach
    /// it there.
    linux_at: std::collections::BTreeMap<orchard_flow::DeviceId, String>,
    /// orchard's cache: this computer's SSH keys for the device's systems.
    cache: std::path::PathBuf,
    /// The Options as they start; the environment's switches count until
    /// the user changes one.
    app_options: orchard_flow::Options,
    /// Since when usbmuxd is without each silent device, and where a
    /// reconnect was tried (`silent::GivenUp`).
    given_up: crate::silent::GivenUp,
    /// What the install worker was last handed (`Flow::approval`).
    approval: Option<orchard_flow::agreed::Approval>,
    /// What the companion's worker was last handed (`Flow::split_approval`).
    split_approval: Option<orchard_flow::agreed::SplitApproval>,
    /// An Apple sign-in that waits for its code.
    login: std::sync::Arc<std::sync::Mutex<Option<crate::access_dopamine::Login>>>,
    /// The session of checkra1n's helper, until it is taken off again.
    checkra1n: std::sync::Arc<std::sync::Mutex<Option<crate::access_checkra1n::Companion>>>,
    /// The devices this run holds, so that no other work touches them.
    held: crate::held::Held,
    /// Where each device was last seen on USB, for the lock of the one the
    /// flow takes up.
    ports: std::collections::BTreeMap<orchard_flow::DeviceId, String>,
    /// The install systems on USB, as they were last seen: what
    /// `Effect::OpenInstall` opens.
    install_systems: std::collections::BTreeMap<orchard_flow::DeviceId, orchard_usb::Device>,
    /// The disk file the Storage question's answer installs into.
    disk_offer: Option<crate::disk_file::DiskFile>,
    observer: O,
}

/// Whether a device in its own iOS may still turn out to be the one the
/// flags name (by ECID, by board): it has told neither yet. One that told
/// its ECID and no board is of none we know.
fn may_be_named(by_ecid: bool, by_board: bool, told_ecid: bool, told_board: bool) -> bool {
    !told_ecid && (by_ecid || (by_board && !told_board))
}

#[cfg(test)]
#[test]
fn a_device_that_told_nothing_yet_may_be_the_named_one() {
    assert!(may_be_named(true, false, false, false) && may_be_named(false, true, false, false));
    assert!(!may_be_named(false, true, false, true), "its board is known: it is compared");
    assert!(!may_be_named(false, true, true, false) && !may_be_named(true, true, true, true), "it told which one it is");
    assert!(!may_be_named(false, false, false, false), "nothing was named");
}

impl<O: Observer> Driver<O> {
    /// Whether the device with this UDID is in Apple's restore ramdisk, where
    /// the ramdisk route put it: it lists like a device running iOS.
    fn in_ramdisk(&self, udid: &str) -> bool {
        crate::ramdisk_access::is_ramdisk(std::path::Path::new(crate::usbmux::SOCKET), udid)
    }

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
        // (The orchard follows the system's channel: no choice of the user's.)
        if (orchard_flow::Options { orchard: o.orchard.clone(), ..self.app_options.clone() }) != *o {
            crate::flags::choose(crate::flags::Chosen {
                palera1n_two: o.palera1n == orchard_flow::Palera1n::Two,
                port_reset: Some(Duration::from_secs(u64::from(o.port_reset.unwrap_or(0)))),
                busy_cpu: o.busy_cpu,
            });
        }
    }

    /// Takes the device `flow` works on, where it is known on USB, and
    /// gives what the flow is to say of the lock: the refusal while another
    /// orchard holds that device, None once this run holds it, and what it
    /// said before while it works on none.
    fn hold(&mut self, flow: &Flow) -> Option<String> {
        let Some(device) = flow.state.working() else {
            return flow.lock_refused.clone();
        };
        // Not seen on USB: nothing to hold it by.
        let port = self.ports.get(&device.id).cloned()?;
        match self.held.adopt(&port) {
            crate::held::Adopted::Held(problem) => {
                if let Some(problem) = problem {
                    self.observer.problem(&problem);
                }
                None
            }
            crate::held::Adopted::InUse(refusal) => {
                if flow.lock_refused.as_ref() != Some(&refusal) {
                    self.observer.problem(&format!("device lock: {refusal}"));
                }
                Some(refusal)
            }
        }
    }

    fn feed(&mut self, flow: Flow, event: Event) -> Flow {
        // Failures carry their reason only in the event: keep it.
        if matches!(event, Event::ChainFailed(_) | Event::AssetFailed(..) | Event::AssetFailedAt(..) | Event::SplitRefused(_) | Event::InstallRefused(_) | Event::InstallRefusedUntouched(_) | Event::InstallFinished { ok: false } | Event::SplitFinished { ok: false }) {
            self.observer.problem(&format!("failed: {event:?}"));
        }
        // A link's system: its name and wordmark as soon as the list is in.
        if let (true, Some(id), Event::Systems(_)) = (self.one_app, &self.only_system, &event) {
            let list = self.distributions.lock().expect("distributions").clone();
            if let Some(d) = crate::distributions::find(&list, id) {
                orchard_flow::set_system_name(&d.system.name);
                self.observer.system(d);
            }
        }
        let starting = flow.start_under_way();
        let (mut next, mut effects) = step(self.app, flow, event);
        // What the install may do to the storage reaches its worker as the
        // flow has it, before this step's effects: the approval itself
        // (the device, what goes, the layout written on), never a switch.
        // An approved whole disk is there before the install system shows
        // up, so the worker's first look is held against it.
        // Likewise what the helper may change of it, for the companion's worker.
        let split = next.split_approval.as_deref().cloned();
        if split != self.split_approval {
            self.split_approval = split.clone();
            let _ = self.companion_jobs.send(CompanionJob::Approved(split));
        }
        let approval = next.approval.as_deref().cloned();
        if approval != self.approval {
            self.approval = approval.clone();
            let _ = self.jobs.send(Job::Approval(approval));
        }
        // The Options' "Orchard version": what is fetched from here on is that Orchard's.
        self.executor.set_orchard(&next.options.orchard);
        // The ramdisk route's files are fetched for as long as the flow
        // holds them as asked for.
        self.executor.want_ramdisk(wants_ramdisk(&next), self.ramdisk_files.as_deref());
        // One piece of work on a device at a time: the device the flow
        // works on is held before anything is done to it. One that another
        // orchard holds is left to it: nothing is sent to it, and the
        // refusal goes to the screen.
        let said = self.hold(&next);
        let refused = said.is_some() && next.state.working().is_some();
        if said != next.lock_refused {
            // (What that step asks to be fetched is fetched: the flow
            // counts every asking, and holds the asset as under way.)
            let (after, more) = step(self.app, next, Event::LockRefused(said));
            next = after;
            effects.extend(more.into_iter().filter(|e| matches!(e, Effect::Fetch(_))));
        }
        // A start the flow no longer waits for (given up, gone on, Back,
        // Quit): the tool still running for it (gaster's entry) is ended
        // now, before this step's effects start anything new, rather than
        // going on against the device until its time limit (orchard#943).
        if starting && !next.start_under_way() && orchard_device::host::stop_tool() {
            orchard_cache::note!("{} start left: stopping the tool that still runs for it", crate::install::stamp());
        }
        self.observer.stepped(&next);
        // The list that was read before the start, for the flow's question.
        let mut systems_here = None;
        // The run ends with this step: what it still sends a device goes
        // out before it does.
        let quitting = effects.contains(&Effect::Quit);
        for effect in effects {
            hide_secrets(&effect);
            let acts_on_device = matches!(
                effect,
                Effect::BootInstallEnv(_)
                    | Effect::BootIpadosWithOverlay(_)
                    | Effect::StartSplit { .. }
                    | Effect::Resize { .. }
                    | Effect::CancelSplit
                    | Effect::OpenInstall(_)
                    | Effect::PrepareInstall
                    | Effect::StartInstall(_)
                    | Effect::RestartStream
                    | Effect::ListEntries(_)
                    | Effect::BootEntry(_)
                    | Effect::LeaveProxy(_)
                    | Effect::PrepareRecovery(_)
                    | Effect::RestartFromRecovery(_)
                    | Effect::EnterRecovery(_)
                    | Effect::RestartLinuxIntoRecovery(_)
                    | Effect::RestartLinuxWithPassword { .. }
                    | Effect::InstallHelper(_)
                    | Effect::InstallHelperAgain(_)
                    | Effect::RemoveHelper(_)
                    | Effect::EnterKdfu { .. }
                    | Effect::Reconnect { .. }
            );
            // (A reconnect that doesn't go out says so: the flow waits
            // for its end.)
            let skipped = |effect: &Effect, events: &Sender<Event>| {
                if let Effect::Reconnect { port } = effect {
                    let _ = events.send(Event::ReconnectSkipped { port: port.clone() });
                }
            };
            if acts_on_device && refused {
                self.observer.problem(&format!("device lock: skipped {effect:?}"));
                skipped(&effect, &self.events);
                continue;
            }
            self.observer.effect(&effect);
            if acts_on_device && !self.live {
                self.observer.problem(&format!("not live: skipped {effect:?} (run with --live to act on the device)"));
                skipped(&effect, &self.events);
                continue;
            }
            match effect {
                Effect::FetchSystems if self.listed => {
                    let list = self.distributions.lock().expect("distributions");
                    systems_here = Some(list.iter().map(|d| d.system.clone()).collect());
                }
                Effect::FetchSystems => {
                    // Until it can be read: every 10 s, the screen says why meanwhile.
                    let (executor, events, slot) = (self.executor.clone(), self.events.clone(), self.distributions.clone());
                    std::thread::spawn(move || loop {
                        match crate::distributions::fetch(&executor) {
                            Ok(list) => {
                                let systems = list.iter().map(|d| d.system.clone()).collect();
                                *slot.lock().expect("distributions") = list;
                                let _ = events.send(Event::Systems(systems));
                                return;
                            }
                            Err(e) => {
                                orchard_cache::note!("{} systems: {e} (trying again in 10 s)", crate::install::stamp());
                                if events.send(Event::SystemsFailed(e.to_string())).is_err() {
                                    return;
                                }
                                std::thread::sleep(Duration::from_secs(10));
                            }
                        }
                    });
                }
                Effect::UseSystem(ref chosen) => {
                    let list = self.distributions.lock().expect("distributions").clone();
                    match crate::distributions::find(&list, &chosen.id) {
                        Some(d) => {
                            orchard_cache::note!("{} system: {} ({}), from {}", crate::install::stamp(), d.system.name, chosen.channel.name(), d.repository);
                            self.executor.set_system(&d.repository, d.tags.as_deref(), chosen.channel);
                            self.executor.set_chosen(Some(chosen.clone()));
                            orchard_flow::set_system_name(&d.system.name);
                            self.observer.system(d);
                        }
                        None => self.observer.problem(&format!("system {} is not in orchard's list", chosen.id)),
                    }
                }
                Effect::Notify(text) => records::notify(&text),
                Effect::FixUsbmuxd => {
                    let events = self.events.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = crate::usbmuxd_fix::fix() {
                            orchard_cache::note!("usbmuxd: {e}");
                            let _ = events.send(Event::UsbmuxdFixFailed(e.to_string()));
                        }
                    });
                }
                Effect::RequestUsbAccess => {
                    let events = self.events.clone();
                    std::thread::spawn(move || match usb_access::request() {
                        Ok(()) => drop(events.send(Event::UsbAccessGranted)),
                        Err(e) => orchard_cache::note!("usb access: {e}"),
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
                    orchard_device::host::stop_tool_and_wait(Duration::from_secs(2));
                    self.observer.quit()
                }
                // The Storage question's answer: what starts or opens an
                // install system from here does it for the file.
                Effect::UseDiskFile => {
                    let disk = self.disk_offer.clone().unwrap_or(crate::disk_file::DiskFile { file: None, clash: crate::disk_file::Clash::Another, answers: None });
                    self.executor.use_disk_file(disk);
                }
                // Held back when it showed up, or asked for again: on a
                // session of its own, so that it is read as it is now.
                Effect::OpenInstall(id) => match (next.state.device().filter(|device| device.id == id), self.install_systems.get(&id)) {
                    (Some(device), Some(usb)) => drop(self.jobs.send(Job::Reopen { usb: Box::new(usb.clone()), device: device.clone() })),
                    _ => orchard_cache::note!("{} install: the install system of {} is no longer on USB: not opened", crate::install::stamp(), id.0),
                },
                Effect::PrepareInstall => drop(self.jobs.send(Job::Prepare)),
                Effect::StartInstall(account) => drop(self.jobs.send(Job::Start(account))),
                Effect::RestartStream => drop(self.jobs.send(Job::Restart)),
                Effect::ListEntries(_) => {
                    self.choose(&next, true);
                    if let Some(device) = next.state.device() {
                        // Asked to list, or for one entry: the computer picks.
                        // Else m1n1 starts the system by itself.
                        // In m1n1's proxy already: nothing is sent to it,
                        // its entries are read through the m1n1 that runs.
                        let parked = next.at.as_ref().is_some_and(|(id, mode)| *id == device.id && *mode == orchard_flow::UsbMode::M1n1);
                        let job = match (parked, next.ask_entry) {
                            (true, _) => crate::launcher::Job::Parked(self.ports.get(&device.id).cloned()),
                            (false, true) => crate::launcher::Job::List(device.clone()),
                            (false, false) => crate::launcher::Job::Start(device.clone()),
                        };
                        drop(self.launcher_jobs.send(job));
                    }
                }
                Effect::BootEntry(id) => drop(self.launcher_jobs.send(crate::launcher::Job::Boot(id))),
                // Nothing is started after all: out of m1n1's proxy, and
                // heard before the run ends (the restart sends no answer).
                Effect::LeaveProxy(_) => {
                    let (done, out) = mpsc::channel();
                    if self.launcher_jobs.send(crate::launcher::Job::Leave(done)).is_ok() {
                        let _ = out.recv_timeout(Duration::from_secs(10));
                    }
                }
                Effect::StartSplit { omarchy_gb } => drop(self.companion_jobs.send(CompanionJob::Split { omarchy_gb })),
                // The silent device at this port, reconnected without a hand
                // on the cable. Looked at again first: only while it is
                // still there in iOS, unlisted, and nobody else's.
                Effect::Reconnect { port } => {
                    self.given_up.tried(&port);
                    let events = self.events.clone();
                    match crate::silent::begin(&crate::silent::Host, &mut self.held, &port) {
                        // Its lock is this run's while the port is switched.
                        crate::silent::Begun::Go(device, lent) => drop(std::thread::spawn(move || {
                            let since = Instant::now();
                            let (how, back) = crate::silent::reconnect(&crate::silent::Host, &device, crate::silent::BACK_WITHIN);
                            orchard_cache::note!("{} usbmuxd gave up on the device at {port}: {how}; {} after {:.1} s", crate::install::stamp(), if back { "back" } else { "not back" }, since.elapsed().as_secs_f64());
                            drop(lent);
                            let _ = events.send(Event::ReconnectEnded { port, back });
                        })),
                        // Another orchard works on it: left alone, and
                        // nothing is asked of the person for it.
                        crate::silent::Begun::Skip(who) => {
                            orchard_cache::note!("{} the device at {port} is not reconnected: {}", crate::install::stamp(), who.lines().next().unwrap_or_default());
                            // Nothing was tried: once it is free, it may be.
                            self.given_up.not_tried(&port);
                            let _ = events.send(Event::ReconnectSkipped { port });
                        }
                        // No longer silent, or gone: nothing is to replug.
                        crate::silent::Begun::Nothing => {
                            orchard_cache::note!("{} the device at {port} is not reconnected: it is no longer silent in iOS", crate::install::stamp());
                            let _ = events.send(Event::ReconnectEnded { port, back: true });
                        }
                    }
                }
                // The storage of a running Linux of ours, as it lists it:
                // read only, over the sign-in its restart uses. One that
                // can't be read is said as such, and nothing is known of it.
                Effect::ReadStorage(id) => {
                    let (cache, location, events) = (self.cache.clone(), self.linux_at.get(&id).cloned(), self.events.clone());
                    std::thread::spawn(move || {
                        let read = match location {
                            Some(location) => crate::storage_now::of_linux(&cache, &orchard_device::select::Selector { location: Some(location), ..Default::default() }),
                            None => Err(orchard_cache::Error::new(orchard_cache::Code::NotFound, "where the device is on USB is not known")),
                        };
                        if let Err(e) = &read {
                            orchard_cache::note!("{} the storage as it runs: {e}", crate::install::stamp());
                        }
                        let _ = events.send(Event::StorageOf { device: id, layout: read.ok() });
                    });
                }
                // The owner answered for the A11's passcode history: the
                // ramdisk route may start on it (it refuses the chip else).
                Effect::ConfirmA11 => crate::ramdisk_access::confirm_a11(),
                Effect::Resize { ipados_bytes } => drop(self.companion_jobs.send(CompanionJob::Resize { ipados: ipados_bytes })),
                // Only our program in the ramdisk can give a shrink up: APFS
                // puts the container back and the device restarts into iOS.
                // Any other helper's goes on by itself.
                Effect::CancelSplit => {
                    let ecid = next.state.device().filter(|d| self.ramdisks.contains_key(&d.id)).map(|d| d.id.0.clone());
                    let (cache, events) = (self.cache.clone(), self.events.clone());
                    std::thread::spawn(move || {
                        let cancelled = match ecid {
                            Some(ecid) => crate::ramdisk_access::cancel(std::path::Path::new(crate::usbmux::SOCKET), &cache, &ecid, Duration::from_secs(90)),
                            None => Ok(false),
                        };
                        orchard_cache::note!("{} cancel the resize: {cancelled:?}", crate::install::stamp());
                        let _ = events.send(match cancelled {
                            Ok(true) => Event::SplitCancelled,
                            Ok(false) => Event::SplitCancelFailed(orchard_flow::SPLIT_CANCEL_LOST.into()),
                            Err(e) => Event::SplitCancelFailed(e.to_string()),
                        });
                    });
                }
                Effect::ContinueSplit { apfs_bytes, splittable_bytes } => {
                    drop(self.companion_jobs.send(CompanionJob::ContinueSplit { apfs_bytes, splittable_bytes }))
                }
                Effect::RefreshLayout => drop(self.companion_jobs.send(CompanionJob::Refresh)),
                Effect::RemoveSnapshot { name } => drop(self.companion_jobs.send(CompanionJob::RemoveSnapshot { name: name.clone() })),
                Effect::RenameSnapshot { name } => drop(self.companion_jobs.send(CompanionJob::RenameSnapshot { name: name.clone() })),
                Effect::PrepareRecovery(id) => crate::recovery_mode::spawn(id, false, self.events.clone()),
                Effect::RestartFromRecovery(id) if quitting => crate::recovery_mode::restart_before_quit(id, Duration::from_secs(6)),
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
                                .and_then(|d| Catalog::open(&executor.data().ok()?).and_then(|c| c.board_chip(&c.board(&d.board)?)).ok())
                                .map(|chip| chip.soc)
                                .unwrap_or_default();
                            let ecid = device.as_ref().map(|d| d.id.0.clone());
                            let started = executor
                                .companion()
                                .and_then(|companion| crate::access_checkra1n::companion(&executor, &soc, ecid.as_deref(), &companion.helper, &token, orchard_flow::system_name()));
                            match (started, device) {
                                (Ok(session), Some(device)) => {
                                    let _ = jobs.send(CompanionJob::Attach { udid: session.udid.clone(), device, token, port: companion::PORT });
                                    *slot.lock().expect("checkra1n") = Some(session);
                                }
                                (Ok(_), None) => {}
                                (Err(e), _) => drop(events.send(Event::ChainFailed(e.to_string()))),
                            }
                        });
                        continue;
                    }
                    // The ramdisk route: Apple's newest restore ramdisk
                    // for the device, with our program answering in it.
                    if matches!(effect, Effect::BootIpadosWithOverlay(_)) && next.helper() == Some(orchard_flow::Helper::Ramdisk) {
                        let (executor, events, jobs, files) = (self.executor.clone(), self.events.clone(), self.companion_jobs.clone(), self.ramdisk_files.clone());
                        let (most, token_file) = (self.ramdisk_start, self.ramdisk_token.clone());
                        let device = next.state.device().cloned();
                        std::thread::spawn(move || {
                            let Some(device) = device else { return };
                            let say = |message: &str| orchard_cache::note!("{} ramdisk: {message}", crate::install::stamp());
                            // Its files may still be on their way, fetched
                            // ahead: waited for, not downloaded twice.
                            executor.ramdisk_settled();
                            let started = crate::ramdisk_access::start(&executor, &device, files.as_deref(), most, &say);
                            match started {
                                Ok(ramdisk) => {
                                    // `orchard ramdisk-shell` finds this boot's token there.
                                    if let Some(file) = &token_file {
                                        if let Err(e) = crate::ramdisk_access::write_token(file, &ramdisk.token) {
                                            orchard_cache::note!("{} ramdisk: its token was not written to {}: {e}", crate::install::stamp(), file.display());
                                        }
                                    }
                                    // What the start has to say (another iOS
                                    // than the installed one) is the flow's.
                                    if let Some(note) = ramdisk.hint.clone() {
                                        let _ = events.send(Event::StartNote(note));
                                    }
                                    drop(jobs.send(CompanionJob::Attach { udid: ramdisk.udid, device, token: ramdisk.token, port: orchard_boards::ramdisk::PROBE_PORT }))
                                }
                                Err(e) => drop(events.send(Event::ChainFailed(e.to_string()))),
                            }
                        });
                        continue;
                    }
                    self.executor.run(&effect, next.state.device())
                }
                // Work the flow asks for that nothing does yet: the flow
                // goes on when the device gets there another way (a restart
                // into recovery mode by hand), and the helper app says so.
                // In our ramdisk no iOS takes that request: the device restarts
                // out of it into iOS, and is asked from there.
                Effect::EnterRecovery(id) if self.ramdisks.contains_key(&id) => {
                    let (tx, rx) = mpsc::channel();
                    let taken = self.companion_jobs.send(CompanionJob::Restart(tx)).is_ok() && rx.recv_timeout(Duration::from_secs(3)) == Ok(true);
                    if !taken {
                        if let Some(udid) = self.ramdisks.get(&id) {
                            let _ = crate::ramdisk_access::restart(std::path::Path::new(crate::usbmux::SOCKET), udid);
                        }
                    }
                }
                Effect::EnterRecovery(id) => enter_recovery(self.udids.get(&id).cloned(), self.events.clone()),
                Effect::RestartLinuxIntoRecovery(id) => restart_linux(self.cache.clone(), self.linux_at.get(&id).cloned(), next.options.asks_linux_password, None, self.events.clone()),
                Effect::RestartLinuxWithPassword { id, password } => restart_linux(self.cache.clone(), self.linux_at.get(&id).cloned(), true, Some(password), self.events.clone()),
                // kDFU from the device's own iOS: kloader over SSH, on a
                // thread of its own; the flow waits for kDFU on USB.
                Effect::EnterKdfu { ref id, ref password } => {
                    let (udid, board) = (self.udids.get(id).cloned(), next.state.device().map(|d| d.board.clone()));
                    let ecid = id.0.clone();
                    // Into DFU mode only (`orchard dfu enter`, `run`,
                    // `launch --disk`): nothing starts the installed system's
                    // entries, so any m1n1 that starts on the board will do.
                    let launches = self.app == App::Launcher && !next.options.stop_in_dfu;
                    // A round for the helper (the 32-bit resize): Apple's
                    // restore system follows kDFU, not m1n1.
                    let after = match &next.state {
                        orchard_flow::State::EnteringKdfu { why, .. } | orchard_flow::State::KdfuPassword { why, .. } if !why.installs() => crate::kloader::After::Ramdisk,
                        _ if launches => crate::kloader::After::M1n1(crate::ibss::ArmUse::Launch),
                        _ => crate::kloader::After::M1n1(crate::ibss::ArmUse::Install),
                    };
                    let (executor, events, password) = (self.executor.clone(), self.events.clone(), password.clone());
                    std::thread::spawn(move || {
                        let (Some(udid), Some(board)) = (udid, board) else {
                            let _ = events.send(Event::KdfuFailed("the device is not known to usbmuxd".into()));
                            return;
                        };
                        let lines = std::sync::Mutex::new(Vec::new());
                        let say = |step: &str| {
                            orchard_cache::note!("{} kdfu: {step}", crate::install::stamp());
                            let mut lines = lines.lock().expect("lines lock");
                            lines.push(step.to_owned());
                            let _ = events.send(Event::StartLog("kloader".into(), lines.clone()));
                        };
                        let outcome = crate::kloader::enter(&executor, &udid, &board, &ecid, after, password.map(|p| p.expose().to_owned()), &say);
                        orchard_cache::note!("{} kdfu: {outcome:?}", crate::install::stamp());
                        let _ = events.send(match outcome {
                            crate::kloader::Outcome::Launched => Event::KdfuLaunched,
                            crate::kloader::Outcome::NeedsPassword => Event::KdfuNeedsPassword,
                            crate::kloader::Outcome::Refused(why) => Event::KdfuRefused(why),
                            crate::kloader::Outcome::Failed(why) => Event::KdfuFailed(why),
                        });
                    });
                }
                Effect::RemoveHelper(_) => {
                    let slot = self.checkra1n.clone();
                    std::thread::spawn(move || {
                        if let Some(session) = slot.lock().expect("checkra1n").take() {
                            if let Err(e) = session.remove() {
                                orchard_cache::note!("{} checkra1n: the helper stays on the device until the next session: {e}", crate::install::stamp());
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
                            let _ = events.send(Event::StartLog("the helper app's install".into(), lines.clone()));
                        };
                        let _ = events.send(match crate::helper_app::install(&executor, &udid, host, &say) {
                            crate::helper_app::Outcome::Installed { token } => {
                                let _ = jobs.send(CompanionJob::Attach { udid, device, token, port: companion::PORT });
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
                        let event = match crate::access_dopamine::login(&executor, apple_id.expose(), password.expose()) {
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
                        let event = match login.code(code.expose()).map(|()| login.next(Duration::from_secs(120))) {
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
                        self.executor.want(crate::exec::tools_of(next.app_for(self.app), &next));
                    }
                    // Which boot files: those of the start in effect, for an
                    // install and for a launch alike.
                    if effect == Effect::Fetch(orchard_flow::Asset::Chain) {
                        self.executor.want_chain(next.chain());
                    }
                    // What comes of a fetch is for this asking of it.
                    let asked = match &effect {
                        Effect::Fetch(asset) => Some(next.assets.asked(*asset)),
                        _ => None,
                    };
                    self.executor.run_asked(&effect, next.state.device(), asked)
                }
                _ => {}
            }
        }
        if self.observer.await_ios(&next.state).is_some() {
            let _ = self.jobs.send(Job::Close);
        }
        self.observer.changed(&next);
        match systems_here {
            Some(systems) => self.feed(next, Event::Systems(systems)),
            None => next,
        }
    }

    fn run(mut self, catalog: Catalog, rx: Receiver<Event>, stop: &std::sync::atomic::AtomicBool) {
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
        // The silent device the flow was last told of, and since when
        // usbmuxd has been without it.
        let mut silent_told: Option<orchard_flow::SilentAt> = None;
        // Since when each device in normal mode has been plugged in, and
        // which of them failed to answer: a device that was just plugged in
        // fails the first questions while usbmuxd and iPadOS set up, which
        // is not yet "not responding".
        let mut plugged_since: std::collections::BTreeMap<String, Instant> = std::collections::BTreeMap::new();
        let mut failed = std::collections::BTreeSet::new();
        // The devices the flow was last told about (Event::Others), and
        // those beside the run's own (Event::Beside).
        let mut others_told: Vec<orchard_flow::Other> = Vec::new();
        let mut beside_told: Vec<orchard_flow::Other> = Vec::new();
        // The device picked among several that the run was narrowed to.
        let mut chosen: Option<orchard_flow::DeviceId> = None;
        // The device the run was started for, before one was picked.
        let only_given = self.only.clone();
        // Sightings in normal or recovery mode wait a moment: a device passes
        // through them on its way to DFU, and screens shouldn't flicker.
        let mut pending: std::collections::BTreeMap<orchard_flow::DeviceId, (Event, Instant)> = std::collections::BTreeMap::new();
        // The ports with a device in iOS since the first look at USB: it is
        // not passing through, so its sighting counts at once.
        let mut settled: Option<std::collections::BTreeSet<String>> = None;
        let mut start = Flow::new();
        start.options = self.app_options.clone();
        start.one_app = self.one_app;
        start.orchard_pinned = self.orchard_pinned;
        // A link's system, or the one the terminal names: taken as the list
        // comes in, and the flow stops on a device it isn't available for
        // before anything of it is downloaded.
        start.only_system = self.only_system.clone();
        start.asks_system = self.asks_system && !self.one_app;
        start.channel = self.channel;
        // The boards USB shows only in download mode: Connect offers their steps.
        start.download_boards = crate::download_boards(&catalog);
        // The boards whose ramdisk start takes any device (through Pongo).
        start.ramdisk_through_pongo = Some(crate::ramdisk_through_pongo(&catalog));
        // The boards whose Touch ID calibration goes with their own system.
        start.touch_id_boards = Some(crate::touch_id_boards(&catalog));
        // The iPad's copy of a split's record is read whenever it is found
        // running iPadOS (split_check); the launcher's flow ignores it.
        start.split_checks = true;
        // An install into a disk file: nothing on the device is written.
        start.disk_install = self.executor.disk_file().is_some();
        let mut flow = self.feed(start, Event::Started);
        // Linux: the user's account can't reach the device until the udev rule is in.
        if usb_access::needed() {
            flow = self.feed(flow, Event::UsbAccessDenied);
        }
        // When the current wait began, for its timeout: a new state, or a new
        // timer within one (the grace period on 1.2, each phase of the
        // guided run from recovery mode).
        let wait_key = |flow: &Flow| (std::mem::discriminant(&flow.state), flow.timer().map(|(name, _)| name));
        let mut waiting = (wait_key(&flow), Instant::now(), false);
        let mut next_poll = Instant::now();
        // Where the device named for this run (Options::only) was last seen.
        let mut named_at: Option<String> = None;
        // Another program that has the run's device open, looked up once a
        // second off this loop (it asks the system's registry).
        let (using_tx, using_rx) = mpsc::channel::<Option<(u32, String)>>();
        let mut using_next = Instant::now();
        let mut using_asked = false;
        // What macOS held back when it was last looked at, for the run log.
        let mut held_back = String::new();
        // usbmuxd while a device running iOS is on USB: since when one is,
        // when it was last asked, and what the flow was told.
        let mut ios_since: Option<Instant> = None;
        let mut muxd_next = Instant::now();
        let mut muxd_said: Option<orchard_flow::Usbmuxd> = None;
        // When the device was last asked whether it runs iOS (`asks_ios`).
        let mut ios_asked: Option<Instant> = None;
        // Since when the flow's device is off USB during its start
        // (Flow::away_timer).
        let mut away: Option<Instant> = None;
        // Which of the flow's waits for Allow runs, and since when.
        let mut held_for: Option<(&'static str, Instant)> = None;
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            let await_ios = self.observer.await_ios(&flow.state).cloned();
            let kind = wait_key(&flow);
            if kind != waiting.0 {
                waiting = (kind, Instant::now(), false);
            }
            if let Some((_, limit)) = flow.timer() {
                if !waiting.2 && waiting.1.elapsed() >= limit {
                    waiting.2 = true;
                    flow = self.feed(flow, Event::Timeout);
                }
            }
            // How long the device has been off USB during its start.
            // How long macOS has held a device back (Flow::held_timer).
            if named_timer_due(&mut held_for, flow.held_timer(), Instant::now()) {
                flow = self.feed(flow, Event::HeldLong);
                // The wait that follows runs from the same moment.
                named_timer_due(&mut held_for, flow.held_timer(), Instant::now());
            }
            match flow.away_timer() {
                Some(after) if away.get_or_insert_with(Instant::now).elapsed() >= after => {
                    away = None;
                    flow = self.feed(flow, Event::AwayLong);
                }
                Some(_) => {}
                None => away = None,
            }
            if Instant::now() >= next_poll {
                next_poll = Instant::now() + Duration::from_millis(500);
                match orchard_usb::list() {
                    Ok(devices) => {
                        let in_ios = devices.iter().filter(|d| d.mode == orchard_usb::Mode::Normal).map(|d| d.location.clone()).collect();
                        settled = Some(still_settled(settled.take(), in_ios));
                        let now = held_back_line(&devices);
                        if now != held_back {
                            orchard_cache::note!("{} usb: {}", crate::install::stamp(), if now.is_empty() { "this Mac holds nothing back any more" } else { &now });
                            held_back = now;
                        }
                        // The flow hears it too: a start that waits for Allow
                        // says so, in place of asking for the plug.
                        // Only the run's own device once its port is known
                        // (the flow's, or the one the run was started or
                        // narrowed for): another device waiting for Allow
                        // is nothing this run waits for.
                        let run_port = flow.state.device().and_then(|d| watcher.location(&d.id)).map(str::to_owned).or_else(|| named_at.clone()).or_else(|| self.only.as_ref().and_then(|only| only.location.clone()));
                        let holds = cfg!(target_os = "macos") && holds_back(&devices, run_port.as_deref());
                        if holds != flow.held_back {
                            flow = self.feed(flow, Event::HeldBack(holds));
                        }
                        // Answers that came in since the last poll.
                        while let Ok((udid, answers)) = asked_rx.try_recv() {
                            asking.remove(&udid);
                            match answers {
                                Ok(answers) => {
                                    self.told.insert(udid.to_ascii_lowercase(), answers.clone());
                                    watcher.learn(&udid, answers)
                                }
                                // usbmuxd may not have it yet: ask again in a while.
                                Err(e) => {
                                    failed.insert(udid.clone());
                                    if lockdown_logged.insert(udid.clone()) {
                                        self.observer.problem(&format!("lockdown: {e} (retrying)"));
                                    }
                                }
                            }
                        }
                        // One of several was picked: the run is for it from
                        // here on, as for a device named at the start, by
                        // its ECID, or (one that tells none) by its port.
                        // It stays so while the device is off USB or comes
                        // back elsewhere; given back by the person
                        // (Event::ChooseAgain), the run is for the devices
                        // it was started for again.
                        if flow.chosen != chosen {
                            chosen = flow.chosen.clone();
                            let port = chosen.as_ref().and_then(|id| watcher.location(id)).map(str::to_owned);
                            match narrowed(&only_given, chosen.as_ref(), port.as_deref()) {
                                Some(only) => {
                                    named_at = if chosen.is_some() { port } else { None };
                                    self.only = only;
                                }
                                None => orchard_cache::note!("{} chosen: the device is not on a known port; the run stays for every device", crate::install::stamp()),
                            }
                        }
                        // A fixed port is known before lockdown supplies an ECID.
                        // Other ports are still listed for tools that require exclusive USB access.
                        let requested_port = |d: &orchard_usb::Device| self.only.as_ref().is_none_or(|only| only.at_requested_port(d));
                        // A device plugged in running iPadOS: ask it who it is,
                        // one question at a time, at most every 5 s. On A11
                        // waiting on Found with a passcode set, re-check so
                        // turning the passcode off clears the block live.
                        let recheck_passcode = matches!(&flow.state, orchard_flow::State::Found { device, .. } if device.a11 && device.passcode == Some(true));
                        for usb in devices.iter().filter(|d| d.mode == orchard_usb::Mode::Normal && requested_port(d)) {
                            let due = |u: &str| lockdown_next.get(u).is_none_or(|t| Instant::now() >= *t);
                            if let Some(udid) = usb.identity.udid.clone().filter(|u| (!watcher.knows(u) || recheck_passcode) && due(u) && !asking.contains(u)) {
                                lockdown_next.insert(udid.clone(), Instant::now() + Duration::from_secs(5));
                                asking.insert(udid.clone());
                                let tx = asked_tx.clone();
                                std::thread::spawn(move || {
                                    let socket = std::path::Path::new(crate::usbmux::SOCKET);
                                    // No iOS answers there: a ramdisk of ours from an
                                    // earlier start says who it is the same way.
                                    let answers = crate::lockdown::ask(socket, &udid)
                                        .or_else(|e| match crate::ramdisk_access::status(socket, &udid) {
                                            Ok(s) => Ok(crate::lockdown::Answers { ecid: Some(s.ecid), product: Some(s.machine), ..Default::default() }),
                                            Err(_) => Err(e),
                                        })
                                        .map_err(|e| e.to_string());
                                    let _ = tx.send((udid, answers));
                                });
                            }
                        }
                        // The CLI is ending this install. Leave the receiver alone: reopening it
                        // cancels its reboot. Use the same USB and lockdown answers as Connect.
                        if let Some(device) = &await_ios {
                            if installing::back_in_ios(&watcher, &devices, &device.id) {
                                self.feed(flow, Event::Attached { device: device.clone(), mode: UsbMode::Normal });
                                return;
                            }
                            continue;
                        }
                        // A device unplugged starts again when it comes back.
                        let plugged: std::collections::BTreeSet<String> =
                            devices.iter().filter(|d| d.mode == orchard_usb::Mode::Normal && requested_port(d)).filter_map(|d| d.identity.udid.clone()).collect();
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
                        // For a program that reconnects such a device: the
                        // one in iOS that was asked and didn't answer (not
                        // our ramdisk, not one this Mac holds back, not one
                        // other work holds), and whether usbmuxd gave up on
                        // it. The flow decides what is done about it.
                        if flow.options.reconnects {
                            let elsewhere: Vec<String> = self.held.elsewhere().map(str::to_owned).collect();
                            let quiet = devices.iter().filter(|d| d.mode == orchard_usb::Mode::Normal && !d.approval_pending && !elsewhere.contains(&d.location)).find(|d| {
                                d.identity.udid.as_ref().is_some_and(|u| plugged.contains(u) && !watcher.knows(u) && failed.contains(u) && !self.in_ramdisk(u))
                            });
                            let now = self.given_up.seen(&crate::silent::Host, quiet, Instant::now());
                            if now != silent_told {
                                silent_told = now.clone();
                                flow = self.feed(flow, Event::Silent(now));
                            }
                        }
                        // usbmuxd: udev starts it when a device running iOS
                        // arrives, so it is asked once one has been there for
                        // MUXD_GRACE; with none on USB it isn't needed.
                        let ios_here = devices.iter().any(|d| d.mode == orchard_usb::Mode::Normal);
                        ios_since = if ios_here { ios_since.or(Some(Instant::now())) } else { None };
                        if Instant::now() >= muxd_next {
                            muxd_next = Instant::now() + Duration::from_secs(1);
                            let now = match ios_since {
                                Some(since) if since.elapsed() >= MUXD_GRACE => crate::usbmux::problem().map(|p| orchard_flow::Usbmuxd { installed: p.installed, command: p.command }),
                                _ => None,
                            };
                            if now != muxd_said {
                                match &now {
                                    Some(p) => orchard_cache::note!("{} usbmuxd: a device running iOS is on USB, and usbmuxd {}{}", crate::install::stamp(), if p.installed { "doesn't answer" } else { "isn't installed" }, p.command.as_ref().map_or_else(String::new, |c| format!(" (fix: {c})"))),
                                    None if muxd_said.is_some() => orchard_cache::note!("{} usbmuxd: answers again", crate::install::stamp()),
                                    None => {}
                                }
                                muxd_said = now.clone();
                                flow = self.feed(flow, Event::Usbmuxd(now));
                            }
                        }
                        // With one device named, the flow hears of no other.
                        // A device that does not tell its ECID (the installed
                        // system, Pongo) is the named one at the port it was at.
                        if let Some(only) = &self.only {
                            let told = devices.iter().find(|d| watcher.ecid(d).is_some_and(|ecid| only.is(d, Some(&ecid))) && only.board_is(watcher.board_of(&catalog, d).as_deref()));
                            if let Some(device) = told {
                                named_at = Some(device.location.clone());
                            }
                        }
                        while let Ok(program) = using_rx.try_recv() {
                            using_asked = false;
                            if program != flow.used_by {
                                flow = self.feed(flow, Event::UsedBy(program));
                            }
                        }
                        let (named, unnamed): (Vec<_>, Vec<_>) = devices.iter().cloned().partition(|d| {
                            self.only.as_ref().is_none_or(|only| {
                                let ecid = watcher.ecid(d);
                                // --device: of that board too, as far as it tells.
                                (only.is(d, ecid.as_deref()) && only.board_is(watcher.board_of(&catalog, d).as_deref())) || (ecid.is_none() && named_at.as_deref() == Some(d.location.as_str()))
                            })
                        });
                        // Who else has the run's device open, where there is exactly one.
                        if !using_asked && Instant::now() >= using_next {
                            using_next = Instant::now() + Duration::from_secs(1);
                            match named.as_slice() {
                                [device] => {
                                    using_asked = true;
                                    let (tx, location) = (using_tx.clone(), device.location.clone());
                                    std::thread::spawn(move || drop(tx.send(crate::using::program(&location))));
                                }
                                _ if flow.used_by.is_some() => flow = self.feed(flow, Event::UsedBy(None)),
                                _ => {}
                            }
                        }
                        // A device running iOS says who it is a moment after it
                        // shows up: until then it is not known to be another.
                        let asked = |d: &orchard_usb::Device| {
                            d.mode == orchard_usb::Mode::Normal
                                && self.only.as_ref().is_some_and(|only| may_be_named(only.ecid.is_some(), only.board.is_some(), watcher.ecid(d).is_some(), watcher.board_of(&catalog, d).is_some()))
                        };
                        // A device in iOS that has yet to tell its ECID or board may be the
                        // named one: until it has, the others are not reported as
                        // all there is ("the device you named is not among these").
                        let unidentified = devices.iter().any(|d| asked(d));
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
                        // The named device is on USB, whether or not the flow
                        // has heard who it is yet (a device in iOS at a named
                        // port answers a moment after it shows up).
                        let named_there = !named.is_empty();
                        let mut unnamed: Vec<_> = unnamed
                            .into_iter()
                            .filter(|d| orchard_usb::apple_device(d) && !asked(d))
                            .collect();
                        // One piece of work on a device at a time: a device in
                        // DFU mode is taken before the flow hears of it, and one
                        // that other work holds is left to it (crate::held).
                        // The guided run from recovery mode sends the device
                        // commands there: it is taken from then on too.
                        let run_at = flow.state.recovery().filter(|r| r.phase.running()).and_then(|r| watcher.location(&r.device.id)).map(str::to_owned);
                        let working_at = flow.state.working().and_then(|d| watcher.location(&d.id)).map(str::to_owned).or(run_at.clone());
                        let mut in_dfu: Vec<&str> = named.iter().filter(|d| d.mode == orchard_usb::Mode::Dfu).map(|d| d.location.as_str()).collect();
                        in_dfu.extend(run_at.as_deref().filter(|port| named.iter().any(|d| d.location == *port)));
                        // A device the flow took up that another orchard
                        // holds is left to it in any mode, until it is free.
                        let elsewhere: Vec<String> = self.held.elsewhere().filter(|port| !in_dfu.contains(port) && named.iter().any(|d| d.location == *port)).map(str::to_owned).collect();
                        in_dfu.extend(elsewhere.iter().map(String::as_str));
                        let look = self.held.look(&in_dfu, working_at.as_deref());
                        for problem in &look.problems {
                            self.observer.problem(problem);
                        }
                        // A device the flow took up as it found it running.
                        self.ports = watcher.locations().clone();
                        let said = self.hold(&flow);
                        if said != flow.lock_refused {
                            flow = self.feed(flow, Event::LockRefused(said));
                        }
                        // The Apple devices beside the run's own, where it is
                        // named or chosen.
                        let beside_usb: Vec<orchard_usb::Device> = if self.only.is_some() { unnamed.clone() } else { Vec::new() };
                        let (named, taken): (Vec<_>, Vec<_>) = named
                            .into_iter()
                            .partition(|d| !look.in_use.iter().any(|(port, _)| *port == d.location));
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
                        self.ports = watcher.locations().clone();
                        // The running Linux systems seen in this look, by name.
                        let mut runs: Vec<(orchard_flow::DeviceId, Option<String>)> = Vec::new();
                        for seen in &seen_events {
                            if let Event::Attached { device, mode: UsbMode::Normal } = seen {
                                // Apple's restore ramdisk (the ramdisk route) is not iOS.
                                match watcher.udid(&device.id) {
                                    Some(udid) if self.in_ramdisk(&udid) => drop(self.ramdisks.insert(device.id.clone(), udid)),
                                    Some(udid) => {
                                        self.ramdisks.remove(&device.id);
                                        self.udids.insert(device.id.clone(), udid);
                                    }
                                    None => {}
                                }
                            }
                            if let Event::Attached { device, mode: UsbMode::Installed } = seen {
                                if let Some(at) = watcher.location(&device.id) {
                                    self.linux_at.insert(device.id.clone(), at.to_owned());
                                    // What it calls itself on USB ("Debian").
                                    let name = named.iter().find(|usb| usb.location == at).and_then(|usb| usb.product.as_deref()).map(str::trim).filter(|name| !name.is_empty());
                                    runs.push((device.id.clone(), name.map(str::to_owned)));
                                }
                            }
                        }
                        // Other Apple devices besides the one being worked on:
                        // neither app goes on until they're gone. An explicit
                        // --ecid/--location isolates this run, so once that
                        // device is known, unrelated connected devices do not
                        // stop it.
                        {
                            let target = flow.state.device().map(|d| d.id.clone());
                            // The run log names the device the flow works on,
                            // in its first lines and its file's name: the
                            // installers', the launcher's and `orchard dfu`'s.
                            if let Some(d) = flow.state.device().filter(|d| !d.board.is_empty()) {
                                let port = watcher.location(&d.id).map(|at| format!(" at {at}")).unwrap_or_default();
                                orchard_cache::runlog::device(&d.board, &format!("{}, {}{port}", d.board, d.name));
                            }
                            // With the named device on USB the others are never
                            // "all there is": `--location` warned "not among
                            // these" for a moment before the iPhone at that port
                            // had said who it is (2026-12-21).
                            let mut others = if self.only.is_some() && (target.is_some() || unidentified || named_there) {
                                Vec::new()
                            } else if target.is_none() && !unnamed.is_empty() {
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
                            // The devices beside a named or chosen one, once
                            // it is there: they never stop the flow as such
                            // (above), only a start by a tool that takes the
                            // first device it finds, which the flow knows.
                            let beside = if (target.is_some() || named_there) && !beside_usb.is_empty() {
                                let mut shown = beside_usb.clone();
                                shown.extend(named.iter().cloned());
                                listed_devices(&catalog, &watcher, &shown, flow.state.device())
                            } else {
                                Vec::new()
                            };
                            if beside != beside_told {
                                beside_told = beside.clone();
                                flow = self.feed(flow, Event::Beside(beside));
                            }
                        }
                        let mut ready = Vec::new();
                        for event in seen_events {
                            match &event {
                                Event::Attached { device, mode: UsbMode::Normal }
                                    if watcher.location(&device.id).is_some_and(|at| settled.as_ref().is_some_and(|s| s.contains(at))) =>
                                {
                                    pending.remove(&device.id);
                                    ready.push(event);
                                }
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
                            let installer = flow.app_for(self.app) == App::Installer;
                            let in_ramdisk = match &event {
                                Event::Attached { device, mode: UsbMode::Normal } => self.ramdisks.contains_key(&device.id),
                                _ => false,
                            };
                            // Our ramdisk, from this run's start or an earlier
                            // run's: with the token kept for the device the
                            // companion's worker attaches, and the flow picks up
                            // at the split, or in the one that runs. Without it
                            // (another computer started it) nothing there can be
                            // changed: it is sent back into iOS once no split runs.
                            // (The run's device only: another unit's ramdisk is
                            // neither connected to nor sent anywhere.)
                            let run_s = |id: &orchard_flow::DeviceId| flow.state.device().is_none_or(|d| d.id == *id || d.id.0.is_empty() || d.id.0.starts_with("udid-"));
                            if let (true, true, Event::Attached { device, mode: UsbMode::Normal }) = (installer, in_ramdisk && matches!(&event, Event::Attached { device, .. } if run_s(&device.id)), &event) {
                                let udid = self.ramdisks.get(&device.id).cloned().unwrap_or_default();
                                match crate::ramdisk_access::saved_token(&self.cache, &device.id.0) {
                                    Some(token) => drop(self.companion_jobs.send(CompanionJob::Attach { udid, device: device.clone(), token, port: orchard_boards::ramdisk::PROBE_PORT })),
                                    None => {
                                        std::thread::spawn(move || {
                                            let socket = std::path::Path::new(crate::usbmux::SOCKET);
                                            orchard_cache::note!("{} ramdisk: Apple's restore system runs from a start this computer has no key for", crate::install::stamp());
                                            // A split there finishes first (at most a day).
                                            for _ in 0..(24 * 360) {
                                                match crate::ramdisk_access::status(socket, &udid) {
                                                    Ok(s) if s.operation.as_deref() == Some("running") => std::thread::sleep(Duration::from_secs(10)),
                                                    _ => break,
                                                }
                                            }
                                            match crate::ramdisk_access::restart(socket, &udid) {
                                                Ok(()) => orchard_cache::note!("{} ramdisk: restarting the device into iOS", crate::install::stamp()),
                                                Err(e) => orchard_cache::note!("{} ramdisk: restart: {e}", crate::install::stamp()),
                                            }
                                        });
                                    }
                                }
                            }
                            if let (true, false, Event::Attached { device, mode: UsbMode::Normal }) = (installer, in_ramdisk, &event) {
                                let udid = watcher.normal_device(&device.id).and_then(|u| u.identity.udid.clone());
                                // The token of the helper that runs there: the
                                // helper app's on the route without DFU, else
                                // the overlay's.
                                let token = |udid: &str| match flow.helper() {
                                    Some(orchard_flow::Helper::Dopamine | orchard_flow::Helper::Amethyst) => crate::helper_app::token(&self.executor, udid),
                                    Some(orchard_flow::Helper::Checkra1n) => self.checkra1n.lock().expect("checkra1n").as_ref().map(|s| s.token.clone()),
                                    _ => self.executor.companion_token(),
                                };
                                // What the iPad says of a split (installer-app.pen g72vG):
                                // read from the device every time, never kept here.
                                if let Some(udid) = udid.clone() {
                                    let watched = match &flow.state {
                                        orchard_flow::State::Splitting { device: d, link, reopened, .. } if d.id == device.id => crate::split_check::Watched {
                                            stayed: *link == orchard_flow::Link::Up && !*reopened,
                                            detached: *link == orchard_flow::Link::Lost,
                                        },
                                        _ => crate::split_check::Watched::default(),
                                    };
                                    crate::split_check::spawn(udid, self.cache.join("logs"), watched, self.events.clone());
                                } else {
                                    // Nothing to ask it with: nothing is known, and Continue goes on.
                                    let _ = self.events.send(Event::SplitChecked(orchard_flow::SplitCheck::Unknown { helper: false }));
                                }
                                // Only the helper of the device the flow is about
                                // (or will be: it has none yet) is connected
                                // to. Another unit's is not this run's.
                                let ours = flow.state.device().is_none_or(|d| d.id == device.id || d.id.0.is_empty() || d.id.0.starts_with("udid-"));
                                if let Some((udid, token)) = udid.filter(|_| ours).and_then(|udid| token(&udid).map(|token| (udid, token))) {
                                    let _ = self.companion_jobs.send(CompanionJob::Attach { udid, device: device.clone(), token, port: companion::PORT });
                                }
                            }
                            // Only the install system of the device the flow
                            // is about (or will be: it has none yet) is opened.
                            // Another unit's is not this run's to read or write.
                            let ours = |id: &orchard_flow::DeviceId| flow.state.device().is_none_or(|d| d.id == *id || d.id.0.is_empty() || d.id.0.starts_with("udid-"));
                            if let (true, Event::Attached { device, mode: UsbMode::Install }) = (installer, &event) {
                                if !ours(&device.id) {
                                    orchard_cache::note!("{} install: the install system of {} is not the run's device: left alone", crate::install::stamp(), device.id.0);
                                } else if let Some(usb) = watcher.install_system(&device.id) {
                                    self.install_systems.insert(device.id.clone(), usb.clone());
                                    // One that an install into a disk file can't
                                    // be opened for yet is the flow's to ask for
                                    // (`Flow::holds_install_open`, `Effect::OpenInstall`).
                                    if !flow.holds_install_open() {
                                        let _ = self.jobs.send(Job::Open { usb: Box::new(usb.clone()), device: device.clone() });
                                    }
                                }
                            }
                            // A Linux of ours runs on it: what it is called.
                            let ran = match &event {
                                Event::Attached { device, mode: UsbMode::Installed } => runs.iter().find(|(id, _)| *id == device.id).map(|(_, name)| name.clone()),
                                _ => None,
                            };
                            // (Of any device on USB, for the picker.)
                            let ran_on = match &event {
                                Event::Attached { device, mode: UsbMode::Installed } => runs.iter().find(|(id, _)| *id == device.id).map(|(id, name)| (id.clone(), name.clone())),
                                _ => None,
                            };
                            flow = self.feed(flow, event);
                            if let Some((device, name)) = ran_on.filter(|(device, name)| flow.runs_on(device) != name.as_deref()) {
                                flow = self.feed(flow, Event::RunsOn { device, name });
                            }
                            if let Some(name) = ran.filter(|name| *name != flow.runs && flow.ctx().at == Some(UsbMode::Installed)) {
                                flow = self.feed(flow, Event::Runs(name));
                            }
                        }
                        // Listed like iOS while the ramdisk is started on it:
                        // its own iOS, or Apple's restore ramdisk? The flow
                        // can't tell them apart on USB, and a ramdisk that
                        // doesn't answer yet is no iOS: only iOS's own answer
                        // counts, asked for every two seconds, off this loop.
                        if let Some((id, udid)) = asks_ios(&flow).filter(|id| !self.ramdisks.contains_key(*id)).and_then(|id| Some((id.clone(), self.udids.get(id)?.clone()))) {
                            if ios_asked.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(2)) {
                                ios_asked = Some(Instant::now());
                                let events = self.events.clone();
                                std::thread::spawn(move || {
                                    let kind = crate::lockdown::query_type(std::path::Path::new(crate::usbmux::SOCKET), &udid);
                                    if answers_as_ios(kind.as_deref().ok()) {
                                        orchard_cache::note!("{} start: the device answers as iOS while the ramdisk is started on it", crate::install::stamp());
                                        let _ = events.send(Event::RunsIos(id));
                                    }
                                });
                            }
                        }
                    }
                    Err(e) => {
                        self.observer.problem(&format!("usb: {e}"));
                        // Linux under root has no rule of its own to offer;
                        // every other host keeps asking as before.
                        if await_ios.is_none() && (!cfg!(target_os = "linux") || usb_access::current_user_uses_usb_rule()) {
                            flow = self.feed(flow, Event::UsbAccessDenied);
                        }
                    }
                }
            }
            // User input and work results, as they come; USB every half second.
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(event) if await_ios.is_some() && !matches!(event, Event::Told(_)) => drop(event),
                Ok(Event::QuitUser) => {
                    if let Some((pid, name)) = &flow.used_by {
                        crate::using::quit(*pid, name);
                    }
                }
                Ok(event) => flow = self.feed(flow, event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// The ports whose device has been in iOS at every look at USB since the
/// first: `before` (none yet: this is the first) still among `now`.
fn still_settled(before: Option<std::collections::BTreeSet<String>>, now: std::collections::BTreeSet<String>) -> std::collections::BTreeSet<String> {
    match before {
        Some(before) => before.intersection(&now).cloned().collect(),
        None => now,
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

/// The devices macOS holds back until Allow is clicked, for the run log;
/// empty where there are none.
fn held_back_line(devices: &[orchard_usb::Device]) -> String {
    let held: Vec<String> = devices.iter().filter(|d| d.approval_pending).map(|d| format!("{:?} at {}", d.mode, d.location)).collect();
    if held.is_empty() { String::new() } else { format!("this Mac holds back until Allow is clicked: {}", held.join(", ")) }
}

/// Whether macOS holds back the run's device (`Event::HeldBack`): the
/// one at `run_port` once that is known, and until then any device, since
/// one that is held back can't say which one it is.
fn holds_back(devices: &[orchard_usb::Device], run_port: Option<&str>) -> bool {
    devices.iter().any(|d| d.approval_pending && run_port.is_none_or(|port| d.location == port))
}

#[cfg(test)]
mod settled_tests {
    use super::{held_back_line, holds_back, still_settled};

    /// Recheck 5. Held back counts for the run's port once it is known:
    /// another device that waits for Allow doesn't make this run wait.
    #[test]
    fn only_the_runs_device_counts_as_held_back_once_its_port_is_known() {
        let device = |location: &str, approval_pending| orchard_usb::Device { mode: orchard_usb::Mode::Dfu, system: None, location: location.into(), address: 1, product: None, identity: Default::default(), approval_pending };
        let usb = [device("0x11", false), device("0x22", true)];
        // No port known yet (nothing found, nothing named): any device.
        assert!(holds_back(&usb, None));
        assert!(!holds_back(&[device("0x11", false)], None) && !holds_back(&[], None));
        // The run's device is at 0x11: the other one's question is its own.
        assert!(!holds_back(&usb, Some("0x11")));
        assert!(holds_back(&usb, Some("0x22")));
        assert!(holds_back(&[device("0x11", true), device("0x22", true)], Some("0x11")));
        // Off USB for the moment: nothing of its is held back.
        assert!(!holds_back(&usb, Some("0x33")));
        // The log still names every one of them.
        assert_eq!(held_back_line(&usb), "this Mac holds back until Allow is clicked: Dfu at 0x22");
    }

    #[test]
    fn a_device_macos_holds_back_is_named_in_the_log() {
        let device = |approval_pending| orchard_usb::Device { mode: orchard_usb::Mode::M1n1, system: None, location: "0x1130000".into(), address: 1, product: None, identity: Default::default(), approval_pending };
        assert_eq!(held_back_line(&[device(false)]), "");
        assert_eq!(held_back_line(&[device(false), device(true)]), "this Mac holds back until Allow is clicked: M1n1 at 0x1130000");
    }

    #[test]
    fn only_a_device_in_ios_since_the_first_look_is_settled() {
        let ports = |p: &[&str]| p.iter().map(|p| (*p).to_owned()).collect::<std::collections::BTreeSet<_>>();
        let first = still_settled(None, ports(&["0x1"]));
        assert_eq!(first, ports(&["0x1"]));
        // Plugged in later: waits as before. Gone once: no longer settled.
        let second = still_settled(Some(first), ports(&["0x1", "0x2"]));
        assert_eq!(second, ports(&["0x1"]));
        let gone = still_settled(Some(second), ports(&[]));
        assert!(still_settled(Some(gone), ports(&["0x1"])).is_empty());
    }
}

/// Which device the run is for once one of several was picked
/// (`Flow::chosen`): the one it was started for (`given`), narrowed to the
/// pick by its ECID, or by its port (`port`) for one that tells none (an
/// id with a dash). The pick given back (`chosen` None): as it was
/// started. None: a pick that tells no ECID and whose port isn't known
/// can't be told from the others, and nothing changes.
fn narrowed(given: &Option<crate::Only>, chosen: Option<&orchard_flow::DeviceId>, port: Option<&str>) -> Option<Option<crate::Only>> {
    let Some(id) = chosen else { return Some(given.clone()) };
    let mut only = given.clone().unwrap_or_default();
    match id.0.contains('-') {
        false => only.ecid = Some(id.0.clone()),
        true => only.location = Some(port?.to_owned()),
    }
    Some(Some(only))
}

/// The device the ramdisk is being started on, while it lists on USB like
/// one running iOS: what it runs is asked of it ([`answers_as_ios`]).
fn asks_ios(flow: &Flow) -> Option<&orchard_flow::DeviceId> {
    let orchard_flow::State::WaitingForIpados { device, .. } = &flow.state else { return None };
    let listed = flow.at.as_ref().is_some_and(|(id, mode)| *id == device.id && *mode == UsbMode::Normal);
    (listed && flow.helper() == Some(orchard_flow::Helper::Ramdisk)).then_some(&device.id)
}

/// Whether what answered on a device's lockdown port is iOS itself. Apple's
/// restore ramdisk answers as `restored`, and one that is still coming up
/// (or a device that says nothing yet) doesn't answer: neither is iOS, so a
/// start is never called failed for a ramdisk that is slow to answer.
fn answers_as_ios(kind: Option<&str>) -> bool {
    kind == Some("com.apple.mobile.lockdown")
}

/// Whether the ramdisk route's files are wanted: for as long as the flow
/// holds them as asked for (under way, here, or failed), and not by
/// whether a helper is in effect at this moment. A device that drops off
/// USB has no helper for a step, and its files are still on their way: a
/// fetch ended there said nothing, and the flow waited for it for good.
fn wants_ramdisk(flow: &Flow) -> bool {
    flow.assets.ramdisk != orchard_flow::assets::AssetState::NotStarted
}

/// A timer the flow names (`Flow::held_timer`): started when its name
/// first shows or changes, due once when its time is over, and dropped
/// when the flow names none. True when it is due now.
fn named_timer_due(running: &mut Option<(&'static str, Instant)>, timer: Option<(&'static str, Duration)>, now: Instant) -> bool {
    let Some((name, after)) = timer else {
        *running = None;
        return false;
    };
    match *running {
        Some((known, since)) if known == name => {
            let due = now.duration_since(since) >= after;
            if due {
                *running = None;
            }
            due
        }
        _ => {
            *running = Some((name, now));
            false
        }
    }
}

#[cfg(test)]
mod timer_tests {
    use super::*;

    /// Only iOS's own answer makes a ramdisk's start a failed one: Apple's
    /// restore ramdisk, and a device that doesn't answer yet, are no iOS.
    /// Asked only while the ramdisk is started on a device listed like iOS.
    #[test]
    fn only_a_device_that_answers_as_ios_fails_the_ramdisks_start() {
        assert!(answers_as_ios(Some("com.apple.mobile.lockdown")));
        assert!(!answers_as_ios(Some("com.apple.mobile.restored")) && !answers_as_ios(None));
        assert_eq!(asks_ios(&Flow::new()), None);
    }

    /// Recheck 2, the driver's half. The run is narrowed to the picked
    /// device by its ECID on whatever port, and stays so with the device
    /// off USB (nothing asks again until the flow's pick changes); the
    /// other device on USB is not the run's. Given back, the run is as it
    /// was started.
    #[test]
    fn the_run_stays_narrowed_to_the_picked_device_until_it_is_given_back() {
        use orchard_flow::DeviceId;
        let usb = |location: &str| orchard_usb::Device { mode: orchard_usb::Mode::Normal, system: None, location: location.into(), address: 1, product: None, identity: Default::default(), approval_pending: false };
        let picked = DeviceId("0x1A2B".into());
        let only = narrowed(&None, Some(&picked), Some("0x11")).unwrap().unwrap();
        assert_eq!((only.ecid.as_deref(), only.location.as_deref()), (Some("0x1A2B"), None));
        // Its own ECID on any port; never the other device, nor one that
        // hasn't told its ECID yet.
        assert!(only.is(&usb("0x11"), Some("0x1A2B")) && only.is(&usb("0x22"), Some("0x1A2B")), "back on another port");
        assert!(!only.is(&usb("0x22"), Some("0x9999")) && !only.is(&usb("0x11"), None));
        // One that tells no ECID is the device at its port: another port's
        // is not it.
        let by_port = narrowed(&None, Some(&DeviceId("me-1f2e".into())), Some("0x11")).unwrap().unwrap();
        assert!(by_port.is(&usb("0x11"), None) && !by_port.is(&usb("0x22"), None));
        assert_eq!(narrowed(&None, Some(&DeviceId("me-1f2e".into())), None), None, "no port known: not narrowed to nothing");
        // A run started for a board keeps that with the pick.
        let board = Some(crate::Only { board: Some("j71b".into()), ..Default::default() });
        assert_eq!(narrowed(&board, Some(&picked), None).unwrap().unwrap().board.as_deref(), Some("j71b"));
        // Given back: as it was started.
        assert_eq!(narrowed(&None, None, None), Some(None));
        assert_eq!(narrowed(&board, None, Some("0x11")), Some(board.clone()));
        // With the flow: the pick outlives the device leaving USB on Found,
        // so the driver has nothing to un-narrow; ChooseAgain gives it back.
        let app = App::Installer;
        let device = |id: &str| orchard_flow::Device { id: DeviceId(id.into()), ..crate::demo::device() };
        let mut flow = Flow::new();
        for event in [Event::Started, Event::Attached { device: device("0x1A2B"), mode: UsbMode::Normal }, Event::Attached { device: device("0x9999"), mode: UsbMode::Normal }, Event::ChooseDevice(picked.clone()), Event::Detached { id: picked.clone() }] {
            flow = orchard_flow::step(app, flow, event).0;
        }
        assert_eq!(flow.chosen, Some(picked));
        flow = orchard_flow::step(app, flow, Event::ChooseAgain).0;
        assert_eq!(flow.chosen, None);
    }

    /// The ramdisk route's files stay wanted across a drop-off on Found
    /// (no helper for a step), and are dropped with another helper chosen.
    #[test]
    fn the_ramdisk_files_stay_wanted_while_the_flow_holds_them() {
        use orchard_flow::{step, Helper, UsbMode};
        let app = App::Installer;
        let options = orchard_flow::Options { recommend_named: true, wait_for_start: true, settles_storage: true, ..Default::default() };
        let mut device = crate::demo::device();
        device.os = orchard_flow::OsVersion::Exact(orchard_flow::Version(16, 5, 0));
        device.routes.access.insert(0, orchard_flow::Access { named: true, helper: Helper::Ramdisk, versions: vec![(orchard_flow::Version(12, 0, 0), None)] });
        let mut flow = Flow { options: options.clone(), ..Flow::new() };
        assert!(!wants_ramdisk(&flow));
        for event in [Event::Started, Event::Attached { device: device.clone(), mode: UsbMode::Normal }] {
            flow = step(app, flow, event).0;
        }
        assert_eq!(flow.helper(), Some(Helper::Ramdisk));
        assert!(wants_ramdisk(&flow));
        flow = step(app, flow, Event::Detached { id: device.id.clone() }).0;
        assert!(flow.helper().is_none() && wants_ramdisk(&flow), "off USB: no helper, and still wanted");
        flow = step(app, flow, Event::Attached { device, mode: UsbMode::Dfu }).0;
        assert!(wants_ramdisk(&flow));
        for event in [Event::SetOptions(orchard_flow::Options { helper: Some(Helper::Palera1n), ..options }), Event::OptionsDone] {
            flow = step(app, flow, event).0;
        }
        assert!(!wants_ramdisk(&flow));
    }

    /// The flow's waits for Allow, on the driver's clock: 15 s, then the
    /// rest of the 120 s, each said once; nothing once nothing is held back.
    #[test]
    fn the_held_back_timers_are_due_once_each_and_start_anew() {
        let mut flow = Flow::new();
        let mut running = None;
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut said = Vec::new();
        flow = orchard_flow::step(App::Installer, flow, Event::HeldBack(true)).0;
        for second in 0..200 {
            // Allow is clicked at 150 s, and macOS asks again at 160 s.
            if second == 150 || second == 160 {
                flow = orchard_flow::step(App::Installer, flow, Event::HeldBack(second == 160)).0;
            }
            if named_timer_due(&mut running, flow.held_timer(), at(second)) {
                flow = orchard_flow::step(App::Installer, flow, Event::HeldLong).0;
                named_timer_due(&mut running, flow.held_timer(), at(second));
                said.push((second, flow.held_long, flow.held_over));
            }
        }
        assert_eq!(said, [(15, true, false), (120, true, true), (175, true, false)]);
    }
}

#[cfg(test)]
mod demo_tests {
    use super::*;

    struct Quiet;
    impl Observer for Quiet {
        fn changed(&mut self, _flow: &Flow) {}
        // The demo's thread outlives the test: it never ends the test run.
        fn quit(&mut self) {}
        fn problem(&mut self, _message: &str) {}
    }

    /// A thread that steps the flow has room for more than a thread's
    /// default 2 MB: frames of over 3 MB fit.
    #[test]
    fn a_thread_that_steps_the_flow_has_a_main_threads_stack() {
        fn deep(left: usize) -> usize {
            let frame = std::hint::black_box([1u8; 64 << 10]);
            if left == 0 { frame[0] as usize } else { deep(left - 1) + frame[left % frame.len()] as usize }
        }
        let (done, heard) = mpsc::channel();
        stepper("test-stepper", move || drop(done.send((deep(3 * 16), std::thread::current().name().map(str::to_owned))))).unwrap();
        assert_eq!(heard.recv_timeout(Duration::from_secs(10)), Ok((49, Some("test-stepper".to_owned()))));
    }

    /// The terminal's `install --demo` with a system picked from the list
    /// (no --index): the release it reads is that system's, not "no system
    /// is chosen to install".
    #[cfg(debug_assertions)]
    #[test]
    fn the_demo_installs_the_system_chosen_from_its_list() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = Options::new(App::Installer);
        options.cache = dir.path().to_owned();
        options.system = Some("omarchy-a".into());
        let handle = start_demo(options.clone(), Quiet).unwrap();
        assert_eq!(handle.executor.index(), crate::distributions::index_ref("OrchardLinux/omarchy-a", None, orchard_flow::Channel::Edge));
        // A system the demo doesn't list is refused at once, as the real one is.
        options.system = Some("nothing".into());
        assert!(start_demo(options.clone(), Quiet).is_err());
        // --index given: that release, whatever the list.
        options.system = Some("omarchy-a".into());
        options.index = Some("file:///x/index.toml".into());
        assert_eq!(start_demo(options, Quiet).unwrap().executor.index(), "file:///x/index.toml");
    }

    /// tools#439: `--channel dev` and `edge` name the system's newest build,
    /// whichever of the two it calls it.
    #[test]
    fn dev_and_edge_name_the_same_channel_of_a_named_system() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = Options::new(App::Installer);
        options.cache = dir.path().to_owned();
        options.system = Some("omarchy-a".into());
        let taken = |options: &mut Options, has: &str, asked: &str| {
            let list = format!("schema = 1\n[[distribution]]\nid = \"omarchy-a\"\nname = \"Omarchy A\"\nrepository = \"OrchardLinux/omarchy-a\"\nchannels = [{{ name = \"stable\" }}{has}]\n");
            options.channel = orchard_flow::Channel::parse(asked);
            executor_for(options, &crate::distributions::parse(&list).unwrap()).map(|e| e.index()).map_err(|e| e.to_string())
        };
        for (own, asked, channel) in [("edge", "dev", orchard_flow::Channel::Edge), ("dev", "edge", orchard_flow::Channel::Dev)] {
            let index = crate::distributions::index_ref("OrchardLinux/omarchy-a", None, channel);
            assert_eq!(taken(&mut options, &format!(", {{ name = \"{own}\" }}"), asked), Ok(index));
        }
        // One it really lacks is still refused.
        for (has, asked) in [(", { name = \"edge\" }", "nightly"), ("", "dev")] {
            let refused = taken(&mut options, has, asked).unwrap_err();
            assert!(refused.contains(&format!("Omarchy A has no {asked} channel")), "{refused}");
        }
    }
}
