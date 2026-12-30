//! The window around the flow, for both programs: the installer and Orchard,
//! the launcher (src/bin). The driver (runtime) polls USB, steps the flow and
//! does the work on its own thread; this draws the flow's view and sends what
//! the user does back as events.
mod assets;
pub mod boot_test;
mod recovery_screen;
mod details;
mod guide;
mod device;
mod input;
mod install_screens;
mod one_app;
mod select;
mod screens;
mod theme;

use gpui::{
    div, point, prelude::*, px, size, App, Application, Bounds, Context, MouseButton, SharedString, TitlebarOptions,
    Window, WindowBounds, WindowOptions,
};
use orchard_flow::{DeviceView, Event, Flow, ScreenKind};
use orchard_runtime::driver::{self, Observer, Options};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use theme::*;

gpui::actions!(installer, [FocusNext, FocusPrevious, CloseDialog, Hide, HideOthers, ShowAll, Quit]);

/// While a dialog is open, only its own controls are keyboard stops; the
/// screen behind sets none (focus trap). `IN_DIALOG` marks the dialog's own.
pub static DIALOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static IN_DIALOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a control being drawn now belongs to the open dialog.
pub fn in_dialog() -> bool {
    IN_DIALOG.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether a control being drawn now may take keyboard focus.
pub fn focusable_now() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    !DIALOG.load(Relaxed) || IN_DIALOG.load(Relaxed)
}

/// Whether the user is moving through the window with the keyboard: focus
/// rings show only then (like a browser's :focus-visible). Tab turns it on,
/// any click turns it off.
pub static KEYBOARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn keyboard() -> bool {
    KEYBOARD.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_keyboard(on: bool) {
    KEYBOARD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The newest flow from the driver, picked up by the window.
#[derive(Clone, Default)]
struct Latest(Arc<Mutex<Option<Flow>>>);

/// The install's stopwatch (3.5 shows it): it runs from Install until the
/// install system reports done. Kept with the flow's events, not with the
/// frames: a covered window draws late.
#[derive(Clone, Copy, Default)]
struct Stopwatch {
    started: Option<Instant>,
    took: Option<Duration>,
}

impl Stopwatch {
    /// The flow is in `state` at `now`; the time taken when the install just ended.
    fn see(&mut self, state: &orchard_flow::State, now: Instant) -> Option<Duration> {
        match state {
            orchard_flow::State::Installing { .. } => {
                self.started.get_or_insert(now);
                None
            }
            orchard_flow::State::Starting { .. } => match (self.started, self.took) {
                (Some(started), None) => {
                    self.took = Some(now.duration_since(started));
                    self.took
                }
                _ => None,
            },
            _ => {
                *self = Stopwatch::default();
                None
            }
        }
    }
}

static STOPWATCH: Mutex<Stopwatch> = Mutex::new(Stopwatch { started: None, took: None });

/// The install's stopwatch as it stands.
fn stopwatch() -> Stopwatch {
    *STOPWATCH.lock().unwrap()
}

/// How long the install took, once it is done.
pub(crate) fn install_took() -> Option<Duration> {
    stopwatch().took
}

struct Bridge {
    latest: Latest,
    /// The last state's name, to log each change once.
    last: String,
}

/// The executor, for the screens that ask it (the SSH name a device comes up as).
static EXECUTOR: std::sync::OnceLock<orchard_runtime::exec::Executor> = std::sync::OnceLock::new();
/// The flow quit: the window's loop ends the app on the main thread.
static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// --demo: the title bar's update states are shown too ([`update_state`]).
static DEMO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the title bar shows of the update: the background look's state; in
/// the demo, "Updating…" for its first 4 s, then "Restart to update".
fn update_state(started: Instant) -> orchard_cli::UpdateState {
    if !DEMO.load(std::sync::atomic::Ordering::Relaxed) {
        return orchard_cli::update_state();
    }
    match started.elapsed() < Duration::from_secs(4) {
        true => orchard_cli::UpdateState::Downloading,
        false => orchard_cli::UpdateState::Ready,
    }
}

/// How far the file the install waits for is, in percent (the account
/// step's "Downloading …: N%").
fn download_percent(flow: &Flow, percent: impl Fn(orchard_flow::assets::Asset) -> u8) -> Option<u8> {
    flow.downloading().map(percent)
}

impl Observer for Bridge {
    fn stepped(&mut self, flow: &Flow) {
        let took = STOPWATCH.lock().unwrap().see(&flow.state, Instant::now());
        if let Some(took) = took {
            eprintln!("{} timing: installed in {:.1}s (Install pressed to done)", orchard_runtime::install::stamp(), took.as_secs_f64());
        }
    }
    fn changed(&mut self, flow: &Flow) {
        // One line per change of state (its name only: states can hold the account).
        let name: String = format!("{:?}", flow.state).chars().take_while(|c| c.is_alphanumeric()).collect();
        if name != self.last {
            eprintln!("{} state: {} -> {name}", orchard_runtime::install::stamp(), self.last);
            self.last = name;
        }
        *self.latest.0.lock().unwrap() = Some(flow.clone());
    }
    fn system(&mut self, system: &orchard_runtime::distributions::Distribution) {
        assets::WORDMARK.set(system.wordmark.clone().map(String::into_bytes));
        // --demo with ORCHARD_DEMO_RELEASE: what the chosen system's release
        // declares, in the words of the terminal's demo cases ("no-account
        // usb-debugging own-kernel" is an Android image), to click through
        // its screens.
        if let Some(declared) = std::env::var("ORCHARD_DEMO_RELEASE").ok().filter(|_| DEMO.load(std::sync::atomic::Ordering::Relaxed)) {
            let says = |what: &str| declared.split_whitespace().any(|word| word == what);
            *SYSTEM_ACCOUNT.lock().unwrap() = Some(SystemAccount { user: "tablet".into(), pin: true, none: says("no-account"), adb: says("usb-debugging"), own_kernel: says("own-kernel") });
            return;
        }
        // The account form's defaults from its release, read off this thread.
        std::thread::spawn(|| {
            if let Some(rel) = EXECUTOR.get().and_then(|e| e.release().ok()) {
                let (own_kernel, adb) = (rel.finishes_itself(), rel.access == orchard_runtime::release::Access::Adb);
                *SYSTEM_ACCOUNT.lock().unwrap() =
                    Some(SystemAccount { user: rel.account_user.unwrap_or_else(|| "user".into()), pin: rel.account_pin, none: rel.no_account, adb, own_kernel });
            }
        });
    }
    fn quit(&mut self) {
        // This runs on the driver's thread. exit() here would run the GL
        // driver's teardown while the main thread still draws (a crash on
        // NVIDIA, orchard#413): the window's loop quits on the main thread
        // instead. Only if it never does (no window left) does this exit.
        QUIT.store(true, std::sync::atomic::Ordering::SeqCst);
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(5));
            std::process::exit(0);
        });
    }
    fn effect(&mut self, effect: &orchard_flow::Effect) {
        eprint!("{} ", orchard_runtime::install::stamp());
        // Not the account (it holds the password).
        if !matches!(effect, orchard_flow::Effect::StartInstall(_)) {
            eprintln!("effect: {effect:?}");
        } else {
            eprintln!("effect: StartInstall");
        }
    }
    fn usb(&mut self, event: &Event) {
        eprintln!("{} usb: {event:?}", orchard_runtime::install::stamp());
    }
}

/// A value moving from one number to another over `millis`, eased out.
#[derive(Clone, Copy)]
pub struct Tween {
    from: f32,
    to: f32,
    at: Instant,
    millis: f32,
    /// When it was last set (every frame that draws it): a tween not drawn
    /// for a while (window in the background) jumps instead of animating
    /// from a stale value.
    touched: Instant,
}

impl Tween {
    fn new(value: f32, millis: f32) -> Tween {
        Tween { from: value, to: value, at: Instant::now(), millis, touched: Instant::now() }
    }

    /// 0…1 through the move, eased out (cubic).
    pub fn progress(&self) -> f32 {
        let t = (self.at.elapsed().as_secs_f32() * 1000. / self.millis).clamp(0., 1.);
        1. - (1. - t).powi(3)
    }

    pub fn value(&self) -> f32 {
        self.from + (self.to - self.from) * self.progress()
    }

    /// Moves to `to` from wherever it is now.
    fn set(&mut self, to: f32) {
        let stale = self.touched.elapsed() > Duration::from_millis(300);
        self.touched = Instant::now();
        if stale {
            // Not drawn for a while: where it should be now, no animation.
            self.from = to;
            self.to = to;
        } else if to != self.to {
            *self = Tween { from: self.value(), to, at: Instant::now(), millis: self.millis, touched: self.touched };
        }
    }
}

/// The two dialogs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Skip,
    /// "Why sign in with an Apple ID?" (7.2).
    WhySignIn,
    /// The Options (2.4, 10.3).
    Options,
    Trouble,
    Erase,
    /// palera1n waits for the cable to be replugged at the device.
    Replug,
    /// The split erases partitions: confirm (2.3).
    SplitErase,
    /// "Use the whole iPad?": erase iPadOS (8.21).
    WholeIpad,
    /// Remove the system snapshot, or restart and remove it: confirm
    /// (8.1c, 8.3g).
    Snapshot,
    /// ⌘Q / close: "Quit the installer?"
    Quit,
    /// ⌘Q / close while the split or the install runs: not now.
    QuitBlocked,
    /// What "Allow SSH from this computer" does (3.2i).
    SshInfo,
    /// The start's Details while the install system starts (3.2e).
    Details,
    /// A download failed for good (retries didn't help): why, and try again.
    Download,
}

/// Whether `leaving` (the screen fading out, if any) draws the account
/// form, whose fields must still exist then.
pub(crate) fn account_screen_leaving(leaving: Option<&orchard_flow::State>) -> bool {
    matches!(leaving, Some(orchard_flow::State::CreateAccount { .. } | orchard_flow::State::ConfirmErase { .. }))
}

/// Whether quitting is refused: while a start is handed to the device
/// (`handing_off`: from the first byte sent until the boot command is all
/// out, either app), while the launcher's start runs until m1n1 took the
/// entry, while the iPad is splitting or installing (the installer).
/// Quitting in any of these leaves the device stuck halfway.
pub fn quit_refused(app: orchard_flow::App, flow: &Flow, handing_off: bool) -> bool {
    use orchard_flow::State;
    handing_off
        || match app {
            orchard_flow::App::Launcher => matches!(flow.state, State::Launching { .. }) || (matches!(flow.state, State::Starting { .. }) && !flow.entry_started),
            _ => matches!(flow.state, State::Splitting { .. } | State::Installing { .. }),
        }
}

/// What a quit request (⌘Q, the close button) shows in the installer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QuitAsk {
    Confirm,
    Blocked,
}

/// The split divider under the pointer: continuous while dragging, sent to
/// the flow in whole gigabytes.
pub struct Drag {
    pub total_gb: f32,
    pub max_gb: f32,
    /// Omarchy A's share in GB, fractional; stays where the user leaves it.
    pub value: f32,
    /// The pointer is holding the divider.
    pub active: bool,
}

/// The split bar's place in the window (its text column, 960 − 2 × 72).
const SPLIT_LEFT: f32 = 72.;
const SPLIT_WIDTH: f32 = 816.;

/// What the window showed last, to animate what changes (spec: Transitions).
struct Shown {
    device: DeviceView,
    /// The device before the last change, while it animates away.
    previous: Option<(DeviceView, Instant)>,
    /// The text column's key: the screen. A tab switch only animates the
    /// step table's height.
    content: ScreenKind,
    content_at: Instant,
    /// +1: the new screen comes from the right; -1: from the left.
    content_direction: f32,
}

const DEVICE_MILLIS: f32 = 420.;
/// The part of a device's appearance in which it fades in; its shadow
/// follows in the rest.
const APPEAR: f32 = 0.6;

/// The window's options as the window was started: the system a link
/// names (`--system`), if any; unset in the launcher and with `--local`.
static LINK: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// What the chosen system's release says for the account screen and the end
/// of the install, once it was read.
struct SystemAccount {
    /// The account user the release creates.
    user: String,
    /// It asks for a lock screen PIN.
    pin: bool,
    /// It has no account for the installer to set (`account = false`).
    none: bool,
    /// "Allow this computer in" is USB debugging (`access = "adb"`).
    adb: bool,
    /// It brings its own kernel (`base = "none"`): installed, not started.
    own_kernel: bool,
}

static SYSTEM_ACCOUNT: Mutex<Option<SystemAccount>> = Mutex::new(None);

impl Installer {
    /// "Orchard", and the system once it is chosen or a link names it.
    fn window_title(&self) -> SharedString {
        if !self.flow.one_app {
            return self.title.clone();
        }
        match self.flow.system.is_some() || self.flow.only_system.is_some() {
            true => format!("Orchard — {}", orchard_flow::system_name()).into(),
            false => "Orchard".into(),
        }
    }
}
const CONTENT_MILLIS: f32 = 260.;
/// The part of a change of screen by which the old text has faded out.
const OLD_OUT: f32 = 0.33;

pub struct Installer {
    /// Which program's flow runs now: the user's choice in the one app.
    app: orchard_flow::App,
    /// The program this window is (the one app's is the installer's).
    program: orchard_flow::App,
    /// A selection shown before the driver's flow has it ([`Installer::select`]).
    pending_select: Option<Event>,
    /// The Select whose menu is open, and its highlighted row.
    pub select_open: Option<select::Open>,
    /// The open menu's scroll, when it scrolls.
    pub select_scroll: gpui::ScrollHandle,
    /// When a menu last closed (a click outside it that lands on its Select).
    pub select_closed_at: Option<Instant>,
    flow: Flow,
    events: Sender<Event>,
    started: Instant,
    /// The distribution the installer installs, for the title.
    title: SharedString,
    shown: Option<Shown>,
    /// The waiting screen's step table, in rows, so its height animates.
    pub rows: Tween,
    /// 1.1's note under the steps (0…1), animating with `rows`.
    pub note: Tween,
    /// "Guide me" (G.1–G.7): when the run started and for which buttons;
    /// None when it isn't running. `guide_fade` darkens the rest (0…1).
    pub guide: Option<(Instant, orchard_flow::Sequence)>,
    pub guide_fade: Tween,
    /// When the guided run from recovery mode entered its current phase,
    /// for the countdowns (recovery_screen::seconds_in).
    pub recovery_since: Option<(std::mem::Discriminant<orchard_flow::recovery::Phase>, Instant)>,
    /// The run's last moment, so its row stays bright while the darkening
    /// fades out after the run.
    pub guide_last: Option<guide::Moment>,
    /// The start's Details panel (2.1p/2.1q): open or not, its height, its
    /// log's scroll, how many log lines were shown, when Copy was pressed.
    pub details_open: bool,
    pub details: Tween,
    pub details_scroll: gpui::ScrollHandle,
    /// "Choose a system"'s and "Start a system"'s list, when it scrolls.
    pub systems_scroll: gpui::ScrollHandle,
    pub details_seen: std::cell::Cell<usize>,
    /// 3.2e: the Details dialog, opened by the (i) beside 3.2's subtitle.
    pub details_info: bool,
    pub copied_at: Option<Instant>,
    /// The account form's fields (3.2): password, repeat, PIN, repeat.
    pub inputs: Option<[gpui::Entity<input::TextInput>; 4]>,
    /// The Apple sign-in's fields (7.1): the Apple ID and its password; and
    /// the code's (7.4). Each exists while its screen shows.
    pub sign_in: Option<[gpui::Entity<input::TextInput>; 2]>,
    pub sign_in_code: Option<gpui::Entity<input::TextInput>>,
    /// iOS's root password, for kDFU from the device's own iOS (kloader).
    pub ios_password: Option<gpui::Entity<input::TextInput>>,
    /// "Why is this necessary?" is open (7.2).
    pub why_sign_in: bool,
    /// The account user the release creates.
    pub username: SharedString,
    /// The release asks for a lock screen PIN.
    pub pin: bool,
    /// The system has no account for the installer to set: no form.
    pub no_account: bool,
    /// "Allow this computer in" is USB debugging for this system.
    pub adb: bool,
    /// The system brings its own kernel: installed, not started.
    pub own_kernel: bool,
    /// The storage layout last shown, for the screens after the split.
    pub layout: Option<orchard_flow::Layout>,
    /// When the current screen appeared (elapsed times, estimates).
    pub since: Instant,
    /// The split divider while it is dragged.
    pub drag: Option<Drag>,
    /// The trouble dialog (1.5) is open.
    pub trouble: bool,
    /// The Options dialog is open, for the helper or for the start.
    pub options_open: Option<orchard_flow::rules::OptionsFor>,
    /// The Options last open, drawn while the dialog fades out.
    pub options_shown: Option<orchard_flow::rules::OptionsFor>,
    /// The flow as the last frame drew it, and the program's flow it ran.
    last_flow: Option<(Flow, orchard_flow::App)>,
    /// The screen being left, while its text fades out under the new one:
    /// its flow, the program's flow and its screen.
    leaving: Option<(Flow, orchard_flow::App, ScreenKind)>,
    /// In the Options: the greyed choice the pointer is on, and the list that is open.
    pub options_tip: Option<usize>,
    /// The SSH explanation (3.2i) is open.
    pub ssh_info: bool,
    /// SSH was allowed for this install: 3.5 shows how to sign in.
    pub ssh_chosen: bool,
    /// The install's progress, eased between the receiver's reports.
    pub progress: Tween,
    /// The window's own focus, so the first Tab has somewhere to start from.
    root_focus: gpui::FocusHandle,
    /// The split divider as a keyboard stop.
    pub slider_focus: gpui::FocusHandle,
    /// Whether to draw the divider's focus ring this frame.
    pub slider_ring: bool,
    /// A new screen opened: focus goes back to the window, so Tab starts at
    /// its first control.
    refocus: bool,
    /// The account form just opened: its password field is to take focus.
    focus_password: bool,
    /// The sign-in's first field is to take focus (its form just opened).
    focus_sign_in: bool,
    /// Whether a dialog showed last frame, to move focus into a new one.
    dialog_was: bool,
    /// The open dialog's default choice.
    pub dialog_focus: gpui::FocusHandle,
    /// What had focus when the dialog opened, to return to on close.
    focus_before_dialog: Option<gpui::FocusHandle>,
    /// The open dialog itself (not a Tab stop).
    pub dialog_root: gpui::FocusHandle,
    /// When a dialog last closed (see screens::pressable).
    pub dialog_closed_at: Option<Instant>,
    /// The dialog showing or fading out, and how far it is shown (0…1).
    pub dialog_kind: Option<DialogKind>,
    pub dialog_fade: Tween,
    /// The erase dialog's content, kept to draw it while it fades out.
    pub erase_shown: Option<(orchard_flow::Layout, bool)>,
    /// The device of an erase dialog that takes the whole device (11.8f),
    /// kept with it while it fades out; None for the other erase dialogs.
    pub erase_whole: Option<orchard_flow::Device>,
    /// The split's erase dialog's content, likewise.
    pub split_erase_shown: Option<(orchard_flow::Layout, bool)>,
    /// The snapshot dialog's content, kept while it fades out.
    pub snapshot_shown: Option<(orchard_flow::Layout, orchard_flow::SnapshotOffer)>,
    /// 8.21 as last shown (layout, approved), kept while it fades out.
    pub whole_shown: Option<(orchard_flow::Layout, bool)>,
    /// The failed asset's dialog's content, likewise: "Try again" clears the
    /// failure while the dialog still fades out.
    pub download_shown: Option<(orchard_flow::assets::Asset, orchard_flow::Cause, String)>,
    /// When the last frame was drawn (ORCHARD_TIMING).
    last_frame: Instant,
    /// The install's stopwatch: from Install to the device's "done".
    /// After "done", 3.4 stays until its bar has filled to 100 % (then 3.5).
    pub finish_hold: Option<Instant>,
    /// A quit request waiting for an answer (installer only).
    pub quitting: Option<QuitAsk>,
    /// Since when the companion is unreachable while the split screen or the
    /// split watches it (after 15 s: tell the user to replug).
    pub companion_lost_at: Option<Instant>,
    /// The newer release's download, as the title bar shows it.
    update: orchard_cli::UpdateState,
    /// How far the system image's download is, as the account step shows
    /// it. Its chunks send no event: the loop below picks it up.
    pub download_percent: Option<u8>,
}

impl Installer {
    /// The companion stayed unreachable for 15 s: a stuck USB link, which a
    /// replug at the iPad clears (seen once, 2026-11-22).
    pub fn link_stuck(&self) -> bool {
        self.companion_lost_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(15))
    }

    /// Whether quitting is refused now (see [`quit_refused`]). "Restart to
    /// update" waits for the same.
    pub fn quit_refused(&self) -> bool {
        quit_refused(self.app, &self.flow, orchard_runtime::handoff::busy())
    }

    /// ⌘Q or the window's close button. The launcher quits; the installer
    /// asks first, and refuses while the iPad is splitting or installing.
    pub fn request_quit(&mut self, cx: &mut Context<Self>) {
        let refused = self.quit_refused();
        if self.app == orchard_flow::App::Launcher {
            // Not while m1n1 still loads the entry over USB: that cuts the start off.
            if refused {
                self.quitting = Some(QuitAsk::Blocked);
                cx.notify();
            } else {
                cx.quit();
            }
            return;
        }
        // Asked only where quitting leaves the device in a state worth
        // saying (the temporary iPadOS, DFU mode, the install system);
        // anywhere else it just quits, as any app.
        if !refused && screens::quit_copy(&self.flow.state).is_none() {
            self.send(Event::Quit);
            return;
        }
        self.quitting = Some(if refused { QuitAsk::Blocked } else { QuitAsk::Confirm });
        cx.notify();
    }

    /// "Restart to update": quits as the quit dialog's Quit does (the flow
    /// restarts the iPad first where it should) and starts the newer
    /// release once this program has exited. Not while quitting is refused.
    fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        if self.quit_refused() {
            return;
        }
        if DEMO.load(std::sync::atomic::Ordering::Relaxed) {
            eprintln!("demo: Restart to update pressed");
            return;
        }
        if let Err(e) = orchard_cli::restart_into_update() {
            eprintln!("update: can't restart into the newer release: {e}");
            return;
        }
        match self.app {
            orchard_flow::App::Launcher => cx.quit(),
            _ => self.send(Event::Quit),
        }
    }

    /// The title bar's right end: "Updating…" while a newer release
    /// downloads, then "Restart to update" (disabled while quitting is
    /// refused); nothing otherwise.
    fn update_corner(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let element = match self.update {
            orchard_cli::UpdateState::Idle => return None,
            orchard_cli::UpdateState::Downloading => screens::status_small("Updating…", self.seconds()).into_any_element(),
            orchard_cli::UpdateState::Ready => {
                let enabled = !self.quit_refused();
                screens::secondary_small("restart-to-update", "Restart to update", enabled, cx, |this, _, cx| this.restart_to_update(cx))
            }
        };
        // Placed over the title bar's right end, so nothing moves when it
        // appears; a press on it doesn't move the window.
        Some(
            div()
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .right(px(16.))
                .flex()
                .items_center()
                .font_family(SANS)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(element)
                .into_any_element(),
        )
    }

    pub fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// A choice that only moves a selection (a list's row, the channel):
    /// shown in this frame, by the same step the driver takes, then sent.
    /// Waiting for the driver's flow (up to a frame of polling later) left
    /// the old row lit while the list had already scrolled.
    pub fn select(&mut self, event: Event) {
        debug_assert!(matches!(event, Event::SelectSystem(_) | Event::SelectEntry(_) | Event::SetChannel(_) | Event::SetOptions(_)));
        let (next, _) = orchard_flow::step(self.program, self.flow.clone(), event.clone());
        self.flow = next;
        self.pending_select = Some(event.clone());
        self.send(event);
    }

    /// The driver's newest flow, with a selection made here kept on it
    /// until the driver's has it too (an older flow on its way must not
    /// light the previous row again).
    fn take_flow(&mut self, flow: Flow) {
        let flow = match self.pending_select.clone() {
            Some(event) => {
                let (applied, _) = orchard_flow::step(self.program, flow.clone(), event);
                if applied == flow {
                    self.pending_select = None;
                }
                applied
            }
            None => flow,
        };
        self.app = flow.app_for(self.program);
        self.flow = flow;
    }

    /// Seconds since the window opened, for the device's animations.
    pub(crate) fn seconds(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    /// Moves the dragged divider to the pointer's x, and tells the flow
    /// when the whole-GB value changes.
    pub fn drag_to(&mut self, x: f32) {
        let Some(drag) = self.drag.as_ref() else { return };
        let ipados = (x - SPLIT_LEFT) / SPLIT_WIDTH * drag.total_gb;
        self.set_split(drag.total_gb - ipados);
    }

    /// Puts the divider at `omarchy_gb` (kept as is, fractional) and tells
    /// the flow when the whole-GB value changes.
    pub fn set_split(&mut self, omarchy_gb: f32) {
        let Some(drag) = self.drag.as_mut() else { return };
        // Never below what the system's release needs.
        drag.value = omarchy_gb.clamp((self.flow.space.minimum_gb() as f32).min(drag.max_gb), drag.max_gb);
        let gb = drag.value.round() as u32;
        if !matches!(self.flow.state, orchard_flow::State::ChooseSplit { omarchy_gb, .. } if omarchy_gb == gb) {
            self.send(Event::SetOmarchySize(gb));
        }
    }

    /// The account form (3.2): its fields exist while it shows, and what is
    /// typed goes to the flow as the account.
    fn sync_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let account = match &self.flow.state {
            orchard_flow::State::CreateAccount { account, .. } => account,
            // The erase confirmation sits between the form's visits: what was
            // typed stays.
            orchard_flow::State::ConfirmErase { .. } => return,
            _ => {
                // The account screen still fades out as the old screen: its
                // fields stay until it is gone (dropping them as the state
                // left aborted the app, tools 0.4.3 and 0.4.4).
                if !account_screen_leaving(self.leaving.as_ref().map(|(flow, _, _)| &flow.state)) {
                    self.inputs = None;
                }
                return;
            }
        };
        if self.inputs.is_none() {
            let field = |cx: &mut Context<Self>, placeholder, mask, digits| cx.new(|cx| input::TextInput::new(cx, placeholder, mask, digits));
            let inputs = [
                field(cx, "", true, None),
                field(cx, "", true, None),
                field(cx, "", true, Some(6)),
                field(cx, "", true, Some(6)),
            ];
            // Back after a start that didn't work: the form opens with what
            // was typed before (the flow keeps it), nothing is typed twice.
            for (input, text) in inputs.iter().zip([&account.password, &account.password_again, &account.pin, &account.pin_again]) {
                if !text.is_empty() {
                    input.update(cx, |input, cx| input.set_text(text, cx));
                }
            }
            // The eye buttons show the fields' state: redraw when a field changes (⌘⇧H).
            for input in &inputs {
                cx.observe(input, |_, _, cx| cx.notify()).detach();
            }
            self.inputs = Some(inputs);
            self.focus_password = true;
        }
        // The password field takes focus as the form opens. gpui drops focus
        // on a field not drawn yet, so ask again until it holds.
        // Without an account there is no field to take it.
        if self.focus_password && !self.no_account && !screens::dialog_open(self) {
            let focus = gpui::Focusable::focus_handle(self.inputs.as_ref().unwrap()[0].read(cx), cx);
            if focus.is_focused(window) {
                self.focus_password = false;
            } else {
                window.focus(&focus);
                window.request_animation_frame();
            }
        }
        let texts: Vec<String> = self.inputs.as_ref().unwrap().iter().map(|i| i.read(cx).text().to_string()).collect();
        let typed = orchard_flow::Account {
            username: self.username.to_string(),
            password: texts[0].clone(),
            password_again: texts[1].clone(),
            pin: texts[2].clone(),
            pin_again: texts[3].clone(),
            ssh: account.ssh,
            pin_asked: self.pin,
            none: self.no_account,
        };
        self.ssh_chosen = account.ssh;
        if typed != *account {
            self.send(Event::EditAccount(typed));
        }
    }

    /// The Apple sign-in (7.1) and its code (7.4): the fields exist while
    /// their screen shows, and what is typed goes to the flow.
    fn sync_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = |cx: &mut Context<Self>, mask| {
            let input = cx.new(|cx| input::TextInput::new(cx, "", mask, None));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        match &self.flow.state {
            orchard_flow::State::HelperSignIn { apple_id, password, .. } => {
                self.sign_in_code = None;
                if self.sign_in.is_none() {
                    self.sign_in = Some([field(cx, false), field(cx, true)]);
                    self.focus_sign_in = true;
                }
                let typed: Vec<String> = self.sign_in.as_ref().unwrap().iter().map(|i| i.read(cx).text().to_string()).collect();
                if typed[0] != apple_id.expose() || typed[1] != password.expose() {
                    self.send(Event::EditSignIn { apple_id: typed[0].as_str().into(), password: typed[1].as_str().into() });
                }
            }
            orchard_flow::State::KdfuPassword { password, .. } => {
                self.sign_in = None;
                self.sign_in_code = None;
                if self.ios_password.is_none() {
                    let input = cx.new(|cx| input::TextInput::new(cx, "alpine", true, None));
                    cx.observe(&input, |_, _, cx| cx.notify()).detach();
                    self.ios_password = Some(input);
                    self.focus_sign_in = true;
                }
                let typed = self.ios_password.as_ref().unwrap().read(cx).text().to_string();
                if typed != password.expose() {
                    self.send(Event::EditIosPassword(typed.into()));
                }
            }
            orchard_flow::State::HelperCode { code, .. } => {
                self.sign_in = None;
                if self.sign_in_code.is_none() {
                    self.sign_in_code = Some(field(cx, false));
                    self.focus_sign_in = true;
                }
                let typed = self.sign_in_code.as_ref().unwrap().read(cx).text().to_string();
                if typed != code.expose() {
                    self.send(Event::EditCode(typed.into()));
                }
            }
            _ => {
                self.sign_in = None;
                self.sign_in_code = None;
                self.ios_password = None;
                self.why_sign_in = false;
                self.focus_sign_in = false;
            }
        }
        if !matches!(self.flow.state, orchard_flow::State::KdfuPassword { .. }) {
            self.ios_password = None;
        }
        // The first field takes focus as the form opens, as the account
        // form's does (asked again until it holds).
        let first = self.sign_in.as_ref().map(|f| f[0].clone()).or_else(|| self.sign_in_code.clone()).or_else(|| self.ios_password.clone());
        if let Some(first) = first.filter(|_| self.focus_sign_in && !screens::dialog_open(self)) {
            let focus = gpui::Focusable::focus_handle(first.read(cx), cx);
            if focus.is_focused(window) {
                self.focus_sign_in = false;
            } else {
                window.focus(&focus);
                window.request_animation_frame();
            }
        }
    }

    /// Notes what changed since the last frame.
    fn track(&mut self, device: DeviceView, kind: ScreenKind) {
        // A dialog belongs to the screen beneath it: opening or closing it
        // doesn't replay the screen's slide-in.
        let content = match kind {
            ScreenKind::SkipConfirmation => ScreenKind::Found,
            ScreenKind::ConfirmErase => ScreenKind::CreateAccount,
            kind => kind,
        };
        let now = Instant::now();
        let Some(shown) = &mut self.shown else {
            device::board_opened(device.open);
            self.shown = Some(Shown { device, previous: None, content, content_at: now - Duration::from_secs(1), content_direction: 1. });
            return;
        };
        // The opened board plays its transition from the moment it shows (5.23).
        let opened = shown.device.open != device.open;
        if opened {
            device::board_opened(device.open);
        }
        if shown.device != device {
            // Opening and closing the board are their own transitions (the
            // zoom into the stick and back out): no cross-fade over them.
            shown.previous = (!opened).then_some((shown.device, now));
            shown.device = device;
        }
        if shown.content != content {
            self.since = now;
            self.refocus = true;
            // A new screen closes the trouble dialog; focus starts afresh.
            self.trouble = false;
            self.options_open = None;
            self.ssh_info = false;
            self.details_info = false;
            self.guide = None;
            self.focus_before_dialog = None;
            // Back when the screen goes back in the flow.
            // Installing from the launcher's last screens goes on, not back.
            let onward = content == ScreenKind::ChooseSystem && matches!(shown.content, ScreenKind::ChooseEntry | ScreenKind::NothingInstalled);
            let back = !onward && (content as u8) < (shown.content as u8);
            // The old screen's text fades out while the new one comes in.
            self.leaving = self.last_flow.clone().map(|(flow, app)| (flow, app, shown.content));
            shown.content = content;
            shown.content_at = now;
            shown.content_direction = if back { -1. } else { 1. };
        }
    }

    /// The device column: waves, and the device morphing from its previous
    /// look (a carousel slide for a new model, a crossfade otherwise).
    /// Where "Guide me" is now, if it runs.
    pub fn guide_moment(&self) -> Option<guide::Moment> {
        let (at, sequence) = self.guide?;
        guide::at(sequence, at.elapsed().as_secs_f32())
    }

    fn device_layer(&mut self) -> gpui::Div {
        let seconds = self.seconds();
        // The buttons follow the run's glow, and fade back with the darkening.
        let fade = self.guide_fade.value();
        let run_glow = self.flow.state.recovery().and_then(recovery_screen::glow);
        let glow = match self.guide {
            _ if run_glow.is_some() => run_glow,
            Some((at, sequence)) => {
                let t = at.elapsed().as_secs_f32();
                Some(guide::Look { levels: guide::levels(sequence, t), fade })
            }
            None if fade > 0.001 => Some(guide::Look { levels: [0.; 4], fade }),
            None => None,
        };
        let shown = self.shown.as_mut().expect("tracked");
        let current = shown.device;
        let mut layer = div().relative().w(px(device::WIDTH)).h(px(device::HEIGHT)).flex_none();
        // "Guide me" fades the waves out while it runs.
        let calm = 1. - self.guide_fade.value();
        if let Some(waves) = device::waves(&current, seconds) {
            if calm > 0.001 {
                layer = layer.child(div().absolute().size_full().opacity(calm).child(waves));
            }
        }
        // Ease out (cubic): the slide starts moving at once and settles gently.
        let ease = |at: Instant| {
            let t = (at.elapsed().as_secs_f32() * 1000. / DEVICE_MILLIS).clamp(0., 1.);
            1. - (1. - t).powi(3)
        };
        // The devices sit in a strip clipped a little wider than the column
        // (room for the shadows), so a slide never runs into the text.
        const CLIP_X: f32 = 75.;
        const CLIP_Y: f32 = 70.;
        const SPACING: f32 = 200.;
        let place = |view: &DeviceView, dx: f32, opacity: f32| {
            div().absolute().left(px(CLIP_X + dx)).top(px(CLIP_Y)).opacity(opacity).child(device::drawing(view, seconds, glow))
        };
        let mut strip = div()
            .absolute()
            .left(px(-CLIP_X))
            .top(px(-CLIP_Y))
            .w(px(device::WIDTH + 2. * CLIP_X))
            .h(px(device::HEIGHT + 2. * CLIP_Y))
            .overflow_hidden();
        match shown.previous {
            Some((old, at)) if at.elapsed().as_secs_f32() * 1000. < DEVICE_MILLIS => {
                let e = ease(at);
                if old.model != current.model {
                    // One strip: both move by the same amount, a device apart.
                    // Fades follow the position: out while leaving, in while arriving.
                    let dir = if model_order(current.model) > model_order(old.model) { 1. } else { -1. };
                    let shift = -dir * SPACING * e;
                    let leaving = (1. - e / 0.5).max(0.);
                    let arriving = ((e - 0.3) / 0.7).clamp(0., 1.);
                    strip = strip.child(place(&old, shift, leaving)).child(place(&current, shift + dir * SPACING, arriving));
                } else if current.open {
                    // The opened board brings its own transition (OfxmA).
                    strip = strip.child(place(&current, 0., 1.));
                } else if !old.visible && current.visible {
                    // The device appears: first itself, without its shadow
                    // (gpui fades every shape on its own, so a fading shadow
                    // showed through the fading device), then its shadow.
                    let shown = (e / APPEAR).clamp(0., 1.);
                    let shade = ((e - APPEAR) / (1. - APPEAR)).clamp(0., 1.);
                    let device = div().absolute().left(px(CLIP_X)).top(px(CLIP_Y)).opacity(shown).child(device::drawing_shaded(&current, seconds, glow, shade));
                    strip = strip.child(device);
                } else if !old.pair && !current.pair && old.visible == current.visible && old.open == current.open {
                    // The same device: its frame and shadow stay solid, and only
                    // the old screen and glyph fade out over the new look (gpui
                    // fades every shape on its own, so fading whole drawings
                    // made the device dip and its layers show through).
                    let screen = div().absolute().left(px(CLIP_X)).top(px(CLIP_Y)).opacity(1. - e).child(device::screen_only(&old, seconds));
                    strip = strip.child(place(&current, 0., 1.)).child(screen);
                } else {
                    strip = strip.child(place(&old, 0., 1. - e)).child(place(&current, 0., e));
                }
            }
            _ => {
                shown.previous = None;
                strip = strip.child(place(&current, 0., 1.));
            }
        }
        layer = layer.child(strip);
        layer
    }

    /// Whether anything on screen moves: waves, the spinner, a transition.
    fn animating(&self, device: &DeviceView) -> bool {
        let busy = |at: Instant, millis: f32| at.elapsed().as_secs_f32() * 1000. < millis;
        let shown = self.shown.as_ref().expect("tracked");
        device.visible && (device.rings || device.glyph == orchard_flow::Glyph::Spinner)
            || shown.previous.is_some_and(|(_, at)| busy(at, DEVICE_MILLIS))
            || busy(shown.content_at, CONTENT_MILLIS)
            || self.rows.progress() < 1.
            || self.note.progress() < 1.
            || self.guide.is_some()
            || self.guide_fade.progress() < 1.
            || (device.model == orchard_flow::Model::FireTvStick && device::board_animating())
            || self.flow.state.recovery().is_some_and(|r| r.phase.running())
            || self.progress.progress() < 1.
            || self.dialog_fade.progress() < 1.
            || matches!(self.flow.state, orchard_flow::State::Splitting { .. })
            // The waiting line's spinner, where no device is drawn: nothing
            // connected, and a device that is to be restarted normally.
            || (!self.flow.welcome && (self.flow.refusing() || self.waiting_line()))
            // Waiting to show the replug hint.
            || (self.companion_lost_at.is_some() && !self.link_stuck())
            // The title bar's "Updating…" spinner.
            || self.update == orchard_cli::UpdateState::Downloading
    }

    /// Whether the screen shows "Looking for a device…" or "Waiting for
    /// iPadOS…".
    fn waiting_line(&self) -> bool {
        match &self.flow.state {
            // The cable art's waves too.
            orchard_flow::State::Connect | orchard_flow::State::Several { .. } => true,
            orchard_flow::State::Found { device, mode, restart, .. } => {
                let view = orchard_flow::rules::found(self.app, &self.flow.options, device, *mode, *restart);
                !view.can_continue && !matches!(view.next, orchard_flow::rules::Next::VersionUnsupported | orchard_flow::rules::Next::PasscodeBlocksPalera1n)
            }
            _ => false,
        }
    }

    /// The text column's slide and fade after a change of screen.
    fn content_motion(&self) -> (f32, f32) {
        let shown = self.shown.as_ref().expect("tracked");
        let t = (shown.content_at.elapsed().as_secs_f32() * 1000. / CONTENT_MILLIS).clamp(0., 1.);
        let e = 1. - (1. - t).powi(3);
        (shown.content_direction * 24. * (1. - e), e)
    }
}

fn model_order(model: orchard_flow::Model) -> u8 {
    match model {
        orchard_flow::Model::IpadHome => 0,
        orchard_flow::Model::IpadNoHome => 1,
        orchard_flow::Model::IphoneHome => 2,
        orchard_flow::Model::IphoneNoHome => 3,
        orchard_flow::Model::Ipod => 4,
        orchard_flow::Model::AppleTvRemote => 5,
        orchard_flow::Model::AppleTvCable => 6,
        orchard_flow::Model::FireTvStick => 7,
        orchard_flow::Model::Galaxy => 8,
    }
}

impl Render for Installer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame_start = Instant::now();
        // Freeze hunting (ORCHARD_TIMING=1): slow frames and long gaps.
        if timing() {
            let gap = self.last_frame.elapsed().as_millis();
            if gap > 250 {
                eprintln!("timing: {gap} ms since the last frame (dialog {:?}, screen {:?})", screens::open_dialog(self).is_some(), orchard_flow::view_flow(self.app, &self.flow).1);
            }
        }
        let watching = matches!(self.flow.state, orchard_flow::State::ChooseSplit { .. } | orchard_flow::State::Splitting { link: orchard_flow::Link::Up, .. });
        if watching && !self.flow.companion {
            self.companion_lost_at.get_or_insert_with(Instant::now);
        } else {
            self.companion_lost_at = None;
        }
        let result = self.render_inner(window, cx);
        // What this frame drew: the screen a change of screen fades out.
        self.last_flow = Some((self.flow.clone(), self.app));
        // Draw every display frame while something moves. Asked last, after
        // this frame has updated everything (a dialog that just started to
        // fade, a tween that just got a new target), so no motion stalls.
        let device_view = orchard_flow::view_flow(self.app, &self.flow).0;
        if self.animating(&device_view) {
            window.request_animation_frame();
        }
        if timing() {
            let took = frame_start.elapsed().as_millis();
            if took > 100 {
                eprintln!("timing: frame took {took} ms");
            }
        }
        self.last_frame = Instant::now();
        result
    }
}

fn timing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ORCHARD_TIMING").is_some())
}

impl Installer {
    fn render_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        // Just installed: 3.4 with its bar filling to 100 % first, then 3.5.
        let held = self.hold_finish(window);
        let real = held.map(|installing| std::mem::replace(&mut self.flow.state, installing));
        let element = self.render_screen(window, cx);
        if let Some(real) = real {
            self.flow.state = real;
        }
        element
    }

    /// While the finished install's bar fills to 100 %: the state to draw
    /// instead of Starting (3.4 at 100 %).
    fn hold_finish(&mut self, window: &mut Window) -> Option<orchard_flow::State> {
        let orchard_flow::State::Starting { device, .. } = &self.flow.state else {
            self.finish_hold = None;
            return None;
        };
        // Only right after an install this window watched (the bar is on).
        if stopwatch().started.is_none() && self.finish_hold.is_none() {
            return None;
        }
        let until = *self.finish_hold.get_or_insert_with(|| Instant::now() + Duration::from_millis(900));
        if Instant::now() >= until {
            return None;
        }
        window.request_animation_frame();
        Some(orchard_flow::State::Installing { device: device.clone(), percent: 100, link: orchard_flow::Link::Up, streamed: true, step: None })
    }

    fn render_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let (device_view, kind) = orchard_flow::view_flow(self.app, &self.flow);
        self.track(device_view, kind);
        if std::mem::take(&mut self.refocus) {
            window.focus(&self.root_focus);
        }
        self.sync_account(window, cx);
        self.sync_sign_in(window, cx);
        self.slider_ring = keyboard() && self.slider_focus.is_focused(window);
        match &self.flow.state {
            orchard_flow::State::ChooseSplit { omarchy_gb, .. } => {
                if self.drag.as_ref().is_some_and(|d| !d.active && d.value.round() as u32 != *omarchy_gb) {
                    self.drag = None;
                }
            }
            _ => self.drag = None,
        }
        let titlebar = div()
            .h(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .font_family(MONO)
            .text_size(px(12.))
            .text_color(c(MUTED))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            // Where the window manager draws its own title bar (Linux with
            // server-side decorations), the title isn't shown a second time.
            .when(cfg!(target_os = "macos") || !matches!(window.window_decorations(), gpui::Decorations::Server), |d| d.child(self.window_title()))
            .relative()
            .children(self.update_corner(cx));
        let visual = div()
            .w(px(360.))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(self.device_layer());
        let padding = if device_view.visible { 56. } else { 72. };
        let mut body = div().flex_1().relative().flex().flex_row().items_center().gap(px(48.)).px(px(padding));
        let (dx, opacity) = self.content_motion();
        // While the new screen fades and slides in, the old one's text fades
        // out where it was, as wide as it was (it vanished in one frame
        // before), behind the device, so nothing dims the device. It is gone
        // within the first third, while the new one is still faint, so it
        // never shows through the new one's boxes; where the device appears,
        // it goes as the device fades in. It fades under a cover in the
        // window's colour, as one piece.
        let since = self.shown.as_ref().map(|s| s.content_at.elapsed().as_secs_f32() * 1000.).unwrap_or(f32::MAX);
        if self.leaving.is_some() && since >= CONTENT_MILLIS.max(APPEAR * DEVICE_MILLIS) {
            self.leaving = None;
        }
        if let Some((flow, app, was)) = self.leaving.clone() {
            let had_device = orchard_flow::view_flow(app, &flow).0.visible;
            // Where the device goes away, its column would stay empty: no fade.
            let appears = !had_device && device_view.visible;
            let gone = if appears { since / (APPEAR * DEVICE_MILLIS) } else { since / (OLD_OUT * CONTENT_MILLIS) }.clamp(0., 1.);
            if gone < 1. && (had_device == device_view.visible || appears) {
                let (now, now_app) = (std::mem::replace(&mut self.flow, flow), std::mem::replace(&mut self.app, app));
                let old = screens::text_column(self, was, cx);
                self.flow = now;
                self.app = now_app;
                let mut cover = c(WINDOW);
                cover.a = 1. - (1. - gone).powi(2);
                let (x, w) = if had_device { (56. + 360. + 48., 440.) } else { (72., 816.) };
                body = body.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(0.))
                        .w(px(w))
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .child(old)
                        .child(div().absolute().left(px(-40.)).right(px(-40.)).top(px(0.)).bottom(px(0.)).bg(cover).occlude()),
                );
            }
        }
        if device_view.visible {
            body = body.child(visual);
        }
        // A dialog traps focus: the screen behind draws without keyboard stops.
        let dialog = screens::dialog_open(self);
        if dialog != self.dialog_was {
            self.dialog_was = dialog;
            // The text fields draw themselves: redraw them so they join (or
            // leave) the Tab order with the dialog.
            let fields = self.inputs.iter().flatten().chain(self.sign_in.iter().flatten()).chain(self.sign_in_code.iter()).chain(self.ios_password.iter()).cloned().collect::<Vec<_>>();
            for input in fields {
                input.update(cx, |_, cx| cx.notify());
            }
            if dialog {
                // Opening: remember what had focus; the dialog itself takes it,
                // so the first Tab reaches its default choice.
                self.focus_before_dialog = window.focused(cx);
                window.focus(&self.dialog_root);
            } else {
                // Closing: back to what had focus, else the screen's start.
                self.dialog_closed_at = Some(Instant::now());
                match self.focus_before_dialog.take() {
                    Some(previous) => window.focus(&previous),
                    None => window.focus(&self.root_focus),
                }
            }
        }
        DIALOG.store(dialog, std::sync::atomic::Ordering::Relaxed);
        // Fade the dialog in, or out keeping the one that was open.
        match screens::open_dialog(self) {
            Some(kind) => {
                self.dialog_kind = Some(kind);
                self.dialog_fade.set(1.);
                if let orchard_flow::State::ConfirmErase { device, layout, approved, .. } = &self.flow.state {
                    self.erase_shown = Some((layout.clone(), *approved));
                    self.erase_whole = device.whole_device.then(|| device.clone());
                }
                if let orchard_flow::State::ChooseSplit { layout, approved, .. } = &self.flow.state {
                    self.split_erase_shown = Some((layout.clone(), *approved));
                    if self.flow.confirming_whole {
                        self.whole_shown = Some((layout.clone(), self.flow.whole_approved));
                    }
                    if let Some((_, offer)) = layout.snapshot_offer() {
                        self.snapshot_shown = Some((layout.clone(), offer));
                    }
                }
                if let Some(failed) = screens::failed_download(self) {
                    self.download_shown = Some(failed);
                }
                if self.options_open.is_some() {
                    self.options_shown = self.options_open;
                }
            }
            None => self.dialog_fade.set(0.),
        }
        let column = screens::text_column(self, kind, cx);
        // The design's text column: 440 px beside the device, 816 px without it.
        let width = if device_view.visible { 440. } else { 816. };
        // The slide in whole screen pixels: fractions make the text shimmer
        // as it moves.
        let scale = window.scale_factor();
        let dx = (dx * scale).round() / scale;
        let slot = div().w(px(width)).flex_none().relative().left(px(dx)).opacity(opacity).child(column);
        body = body.child(slot);
        IN_DIALOG.store(true, std::sync::atomic::Ordering::Relaxed);
        let overlay = screens::overlay(self, cx);
        IN_DIALOG.store(false, std::sync::atomic::Ordering::Relaxed);
        if self.drag.as_ref().is_some_and(|d| d.active) {
            window.request_animation_frame();
        }
        let dragging = self.drag.as_ref().is_some_and(|d| d.active);
        let mut window = div()
            .id("window")
            .track_focus(&self.root_focus)
            // While the divider is dragged, the resize cursor everywhere.
            .when(dragging, |w| w.cursor(gpui::CursorStyle::ResizeLeftRight))
            // ⌘Q and the menu's Quit arrive here while the window has focus:
            // the app-level handler can't reach the window then (gpui holds it
            // during dispatch), so it would do nothing.
            .on_action(cx.listener(|this, _: &Quit, _, cx| this.request_quit(cx)))
            .on_action(cx.listener(|this, _: &CloseDialog, _, cx| {
                // Escape: an open menu first, then the dialog's safe way out.
                if this.close_select() {
                    cx.notify();
                } else if this.quitting.is_some() {
                    this.quitting = None;
                    cx.notify();
                } else if this.trouble {
                    this.trouble = false;
                    cx.notify();
                } else if this.ssh_info {
                    this.ssh_info = false;
                    cx.notify();
                } else if this.details_info {
                    this.details_info = false;
                    cx.notify();
                } else if matches!(this.flow.state, orchard_flow::State::Found { confirm_skip: true, .. }) {
                    this.send(Event::CancelSkip);
                } else if matches!(this.flow.state, orchard_flow::State::ConfirmErase { .. }) || this.flow.confirming_split || this.flow.confirming_whole {
                    this.send(Event::Cancel);
                } else if this.flow.confirming_snapshot {
                    this.send(Event::AskRemoveSnapshot(false));
                } else if this.flow.confirming_restart {
                    this.send(Event::AskRestartSnapshot(false));
                }
            }))
            .on_action(|_: &FocusNext, window, _| {
                set_keyboard(true);
                window.focus_next()
            })
            .on_action(|_: &FocusPrevious, window, _| {
                set_keyboard(true);
                window.focus_prev()
            })
            .capture_any_mouse_down(|_, window, _| {
                set_keyboard(false);
                window.refresh();
            })
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                if this.drag.as_ref().is_some_and(|d| d.active) {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.drag_to(f32::from(e.position.x));
                    } else if let Some(d) = this.drag.as_mut() {
                        d.active = false;
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                // Let go: the divider stays where it was put.
                if let Some(d) = this.drag.as_mut() {
                    d.active = false;
                }
                cx.notify();
            }))
            .relative()
            .size_full().flex().flex_col().bg(c(WINDOW)).text_color(c(TEXT)).font_family(SANS).child(titlebar).child(body);
        if let Some(overlay) = overlay {
            window = window.child(overlay);
        }
        window
    }
}

/// Which program this is.
pub use orchard_flow::App as Kind;

fn options(app: Kind) -> Options {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(Into::into);
    // --launcher: the Orchard launcher (start an installed system) instead.
    let mut options = Options::new(app);
    // The one app: the system is chosen in the window from orchard's list;
    // a link names one (`--system`), with its channel (`--channel`). A local
    // release build (`--local`) installs that build, as before.
    if app == Kind::Installer && !args.iter().any(|a| a == "--local") {
        let text = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
        options.one_app = true;
        options.system = text("--system");
        options.channel = text("--channel").as_deref().and_then(orchard_flow::Channel::parse);
        let _ = LINK.set(options.system.clone());
    }
    options.data = value("--data");
    options.local = value("--local");
    options.companion = value("--companion");
    options.pongo = value("--pongo");
    // A local m1n1 in place of the published one (the Mach-O build for iBSS).
    options.m1n1 = value("--m1n1");
    // One device by its ECID or USB location, as the CLI's --ecid/--location:
    // other Apple devices on USB then don't hold the install up.
    let text = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let (ecid, location) = (text("--ecid"), text("--location"));
    if ecid.is_some() || location.is_some() {
        options.only = Some(orchard_runtime::Only { ecid: ecid.map(|e| orchard_runtime::ecid_key(&e)), location, board: None });
    }
    // Device actions (palera1n, splitting, installing): always in a release
    // build; a debug build only with --live.
    options.live = args.iter().any(|a| a == "--live") || !cfg!(debug_assertions);
    // The Orchard: dev, unless ORCHARD_VERSION says otherwise (development).
    if let Some(orchard) = std::env::var("ORCHARD_VERSION").ok().as_deref().and_then(orchard_flow::Orchard::parse) {
        options.flow_options.orchard = orchard;
        options.orchard_pinned = true;
    }
    let _ = LOGS.set(options.cache.join("logs"));
    options
}

/// The logs folder in orchard's cache (Save log opens it): where this run's
/// log, the tools' logs and the companion's log are written.
pub static LOGS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Runs the window for this program until it quits.
pub fn run(app: Kind) {
    // As ssh's ProxyCommand (the checkra1n helper's session): the cable's
    // connection on this program's input and output, and nothing else.
    let args: Vec<String> = std::env::args().collect();
    // orchard's own usbmux server (Linux without usbmuxd), started detached
    // by this program itself.
    if let [_, command] = args.as_slice() {
        if command == orchard_runtime::usbmux::OWN_COMMAND {
            if let Err(e) = orchard_runtime::usbmux::serve_own() {
                eprintln!("usbmuxd: {e}");
                std::process::exit(1);
            }
            std::process::exit(0);
        }
    }
    if let [_, command, port, udid] = args.as_slice() {
        if command == "usbmux-proxy" {
            if let Ok(port) = port.parse() {
                // ssh shows the proxy's stderr: the real cause of a refused connection.
                if let Err(e) = orchard_runtime::usbmux::proxy(port, udid) {
                    eprintln!("usbmux-proxy: {e}");
                    std::process::exit(1);
                }
            }
            std::process::exit(0);
        }
    }
    if std::env::args().any(|a| a == "--version") {
        println!("{}", orchard_version::get());
        return;
    }
    let latest = Latest::default();
    // --demo: a scripted device to click through every screen; no hardware.
    let demo = std::env::args().any(|a| a == "--demo");
    DEMO.store(demo, std::sync::atomic::Ordering::Relaxed);
    // Our own messages also in logs/<date>-<time>-app.log (…-launcher for
    // Orchard): there's no terminal when started from the app menu.
    if !demo {
        orchard_runtime::session_log::start(if app == Kind::Launcher { "launcher" } else { "app" });
    }
    let started = if demo {
        driver::start_demo(options(app), Bridge { latest: latest.clone(), last: String::new() })
    } else {
        driver::start(options(app), Bridge { latest: latest.clone(), last: String::new() })
    };
    let handle = match started {
        Ok(handle) => handle,
        Err(e) => {
            let name = if app == Kind::Launcher { "Orchard" } else { "The installer" };
            let text = format!("{name} can't start: {e}");
            eprintln!("{text}");
            // Started from the Dock or a menu there is no terminal: say it on screen.
            if cfg!(target_os = "macos") {
                let quoted = text.replace('\\', "\\\\").replace('"', "\\\"");
                let _ = std::process::Command::new("osascript")
                    .args(["-e", &format!("display alert \"{name} can't start\" message \"{quoted}\" as critical")])
                    .status();
            } else {
                // The first alert this desktop has; the terminal's line above stays either way.
                let title = format!("{name} can't start");
                let shown = [
                    ("notify-send", vec!["-u".to_owned(), "critical".to_owned(), title.clone(), text.clone()]),
                    ("zenity", vec!["--error".to_owned(), format!("--title={title}"), format!("--text={text}")]),
                    ("kdialog", vec!["--title".to_owned(), title.clone(), "--error".to_owned(), text.clone()]),
                ]
                .iter()
                .any(|(program, args)| std::process::Command::new(program).args(args).status().is_ok_and(|s| s.success()));
                if !shown {
                    eprintln!("(no notify-send, zenity or kdialog here to show this on screen)");
                }
            }
            std::process::exit(1);
        }
    };
    let _ = EXECUTOR.set(handle.executor.clone());
    let launcher = app == Kind::Launcher;
    let release = if launcher { None } else { handle.executor.release().ok() };
    // Development without a stamp: the name from the release.
    if let Some(rel) = &release {
        orchard_flow::set_system_name(&rel.name);
    }
    let title: SharedString = if launcher || LINK.get().is_some() { "Orchard".into() } else { format!("Orchard — {}", orchard_flow::system_name()).into() };
    let pin = release.as_ref().is_none_or(|r| r.account_pin);
    let username: SharedString = release.and_then(|r| r.account_user).unwrap_or_else(|| "user".into()).into();
    Application::new().with_assets(assets::Assets).run(move |cx: &mut App| {
        let fonts = assets::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect();
        cx.text_system().add_fonts(fonts).expect("fonts");
        input::bind_keys(cx);
        cx.bind_keys([
            gpui::KeyBinding::new("tab", FocusNext, None),
            gpui::KeyBinding::new("shift-tab", FocusPrevious, None),
            gpui::KeyBinding::new("escape", CloseDialog, None),
        ]);
        // The app's name in its menu: "Install <system>" or "Orchard".
        let name: SharedString = if launcher { "Orchard".into() } else { title.split(" — ").nth(1).map(|d| format!("Install {d}")).unwrap_or_else(|| "Orchard Installer".into()).into() };
        if cfg!(target_os = "macos") {
            cx.bind_keys([
                gpui::KeyBinding::new("cmd-h", Hide, None),
                gpui::KeyBinding::new("cmd-alt-h", HideOthers, None),
                gpui::KeyBinding::new("cmd-q", Quit, None),
            ]);
            cx.set_menus(vec![gpui::Menu {
                name: name.clone(),
                items: vec![
                    gpui::MenuItem::action(format!("Hide {name}"), Hide),
                    gpui::MenuItem::action("Hide Others", HideOthers),
                    gpui::MenuItem::action("Show All", ShowAll),
                    gpui::MenuItem::separator(),
                    gpui::MenuItem::action(format!("Quit {name}"), Quit),
                ],
            }]);
        } else {
            // Hiding is the window manager's on Linux (e.g. Super+H in GNOME).
            cx.bind_keys([gpui::KeyBinding::new("ctrl-q", Quit, None)]);
        }
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        let bounds = Bounds::centered(None, size(px(960.), px(640.)), cx);
        let window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.clone()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(16.), px(16.))),
            }),
            // The designs are 960 × 640; the window stays that size.
            is_resizable: false,
            ..Default::default()
        };
        let handle_window = cx.open_window(window, |window, cx| {
            let view = cx.new(|cx| {
                // Pick up the driver's newest flow; redraw for the spinner.
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_millis(33)).await;
                    let next = latest.0.lock().unwrap().take();
                    let alive = this.update(cx, |installer: &mut Installer, cx| {
                        let update = update_state(installer.started);
                        if update != installer.update {
                            installer.update = update;
                            cx.notify();
                        }
                        // A downloaded chunk sends no event: redraw as its percent changes.
                        let percent = download_percent(&installer.flow, orchard_runtime::exec::fetch_percent);
                        if percent != installer.download_percent {
                            installer.download_percent = percent;
                            cx.notify();
                        }
                        if QUIT.load(std::sync::atomic::Ordering::SeqCst) {
                            cx.quit();
                        } else if let Some(flow) = next {
                            // The chosen system's account defaults, once its release was read.
                            if let Some(system) = SYSTEM_ACCOUNT.lock().unwrap().take() {
                                installer.username = system.user.into();
                                installer.pin = system.pin;
                                installer.no_account = system.none;
                                installer.adb = system.adb;
                                installer.own_kernel = system.own_kernel;
                            }
                            installer.take_flow(flow);
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                })
                .detach();
                // A link that names a system opens with its Welcome.
                let welcome = !launcher && LINK.get().is_some_and(Option::is_some);
                if welcome {
                    let _ = handle.events.send(Event::Welcome);
                }
                let program = if launcher { orchard_flow::App::Launcher } else { orchard_flow::App::Installer };
                Installer {
                    app: program,
                    program,
                    pending_select: None,
                    select_open: None,
                    select_scroll: gpui::ScrollHandle::new(),
                    select_closed_at: None,
                    // Welcome from the first frame, before the driver's answer.
                    flow: Flow { welcome, one_app: !launcher && LINK.get().is_some(), ..Flow::new() },
                    events: handle.events.clone(),
                    started: Instant::now(),
                    title: title.clone(),
                    shown: None,
                    rows: Tween::new(4., 280.),
                    note: Tween::new(1., 280.),
                    guide: None,
                    guide_fade: Tween::new(0., 300.),
                    recovery_since: None,
                    guide_last: None,
                    details_open: false,
                    details: Tween::new(0., 220.),
                    details_scroll: gpui::ScrollHandle::new(),
                    systems_scroll: gpui::ScrollHandle::new(),
                    details_seen: std::cell::Cell::new(0),
                    details_info: false,
                    copied_at: None,
                    inputs: None,
                    sign_in: None,
                    sign_in_code: None,
                    ios_password: None,
                    why_sign_in: false,
                    username: username.clone(),
                    pin,
                    layout: None,
                    since: Instant::now(),
                    drag: None,
                    trouble: false,
                    options_open: None,
                    options_shown: None,
                    last_flow: None,
                    leaving: None,
                    options_tip: None,
                    ssh_info: false,
                    ssh_chosen: false,
                    no_account: false,
                    adb: false,
                    own_kernel: false,
                    progress: Tween::new(0., 900.),
                    root_focus: cx.focus_handle(),
                    slider_focus: cx.focus_handle().tab_stop(true).tab_index(0),
                    slider_ring: false,
                    refocus: false,
                    focus_password: false,
                    focus_sign_in: false,
                    dialog_was: false,
                    dialog_focus: cx.focus_handle().tab_stop(true).tab_index(0),
                    focus_before_dialog: None,
                    dialog_root: cx.focus_handle(),
                    dialog_closed_at: None,
                    dialog_kind: None,
                    dialog_fade: Tween::new(0., 150.),
                    last_frame: Instant::now(),
                    finish_hold: None,
                    erase_shown: None,
                    erase_whole: None,
                    split_erase_shown: None,
                    snapshot_shown: None,
                    whole_shown: None,
                    download_shown: None,
                    quitting: None,
                    companion_lost_at: None,
                    update: orchard_cli::UpdateState::Idle,
                    download_percent: None,
                }
            });
            let root = view.read(cx).root_focus.clone();
            window.focus(&root);
            // The close button is a quit request (one window, one app).
            let closing = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = closing.update(cx, |installer, cx| installer.request_quit(cx));
                false
            });
            view
        })
        .expect("window");
        cx.on_action(move |_: &Quit, cx| {
            let _ = handle_window.update(cx, |installer, _, cx| installer.request_quit(cx));
        });
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_flow::{Device, DeviceId, Link, Model, Sequence, State, Support};

    fn ipad() -> Device {
        Device {
            id: DeviceId("1a2b".into()),
            board: "j71b".into(),
            name: "iPad (6th generation)".into(),
            model: Model::IpadHome,
            sequence: Sequence::HomePower,
            support: Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: orchard_flow::Routes::default(),
            arm: false,
            a11: false,
            passcode: None,
            whole_device: false,
        }
    }

    /// "Starting the installed system…" (the launcher's start, in the one
    /// app too): quitting there left the iPad stuck halfway. Refused from
    /// the start until m1n1 took the entry, and wherever a start is being
    /// handed to the device, in either app.
    #[test]
    fn quitting_is_refused_while_a_start_is_handed_to_the_device() {
        use orchard_flow::App;
        let flow = |state| Flow { state, ..Flow::new() };
        let launching = flow(State::Launching { device: ipad() });
        assert!(quit_refused(App::Launcher, &launching, false));
        let starting = flow(State::Starting { device: ipad(), title: "Omarchy A".into() });
        assert!(quit_refused(App::Launcher, &starting, false));
        assert!(!quit_refused(App::Launcher, &Flow { entry_started: true, ..starting }, false));
        let found = flow(State::Found { device: ipad(), mode: orchard_flow::UsbMode::Dfu, confirm_skip: false, restart: false });
        assert!(!quit_refused(App::Launcher, &found, false));
        assert!(!quit_refused(App::Installer, &found, false));
        // The install system's start, iPadOS with the helper: while handed off.
        let booting = flow(State::CreateAccount { device: ipad(), account: Default::default(), env: None, erase_approved: false, slow: false });
        assert!(!quit_refused(App::Installer, &booting, false));
        assert!(quit_refused(App::Installer, &booting, true));
        assert!(quit_refused(App::Launcher, &found, true));
        assert!(quit_refused(App::Installer, &flow(State::Installing { device: ipad(), percent: 3, link: Link::Up, streamed: false, step: None }), false));
    }

    /// The account step's download percent (a user saw 69% stay put: the
    /// chunks sent no event, so it changed only with other redraws): known
    /// while the install waits for a download, gone once nothing does.
    #[test]
    fn the_download_percent_shows_while_the_install_waits_for_a_download() {
        let layout = orchard_flow::Layout { total_gb: 128, ipados_gb: 128, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], goes: None, outside_bytes: 0, stays: vec![] };
        let account = |env| Flow {
            state: State::CreateAccount { device: ipad(), account: Default::default(), env, erase_approved: false, slow: false },
            ..Flow::new()
        };
        let waiting = account(Some(layout));
        assert!(waiting.downloading().is_some());
        assert_eq!(download_percent(&waiting, |_| 69), Some(69));
        assert_eq!(download_percent(&waiting, |_| 70), Some(70));
        // The device isn't ready yet: the hint is its, not the download's.
        assert_eq!(download_percent(&account(None), |_| 69), None);
    }

    /// The account form fading out as the old screen (tools 0.4.3 and
    /// 0.4.4 aborted there: its fields were dropped as the state left).
    #[test]
    fn the_account_fields_stay_while_the_form_fades_out() {
        let account = State::CreateAccount { device: ipad(), account: Default::default(), env: None, erase_approved: false, slow: false };
        assert!(account_screen_leaving(Some(&account)));
        assert!(!account_screen_leaving(Some(&State::InstallFailed { device: ipad() })));
        assert!(!account_screen_leaving(None));
    }

    #[test]
    fn the_stopwatch_runs_from_install_to_done() {
        let device = Device {
            id: DeviceId("1a2b".into()),
            board: "j71b".into(),
            name: "iPad (6th generation)".into(),
            model: Model::IpadHome,
            sequence: Sequence::HomePower,
            support: Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: orchard_flow::Routes::default(),
            arm: false,
            a11: false,
            passcode: None,
            whole_device: false,
        };
        let installing = |percent| State::Installing { device: device.clone(), percent, link: Link::Up, streamed: false, step: None };
        let starting = State::Starting { device: device.clone(), title: "System".into() };
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut watch = Stopwatch::default();
        assert_eq!(watch.see(&State::start(), at(0)), None);
        assert_eq!(watch.see(&installing(0), at(10)), None);
        assert_eq!(watch.see(&installing(99), at(60)), None);
        // Done; whatever comes after (USB events, late frames) doesn't count.
        assert_eq!(watch.see(&starting, at(73)), Some(Duration::from_secs(63)));
        assert_eq!(watch.see(&starting, at(80)), None);
        assert_eq!(watch.took, Some(Duration::from_secs(63)));
        // A failed install starts over.
        assert_eq!(watch.see(&State::InstallFailed { device: device.clone() }, at(90)), None);
        assert!(watch.started.is_none() && watch.took.is_none());
        // A system that starts without an install this window watched: no time.
        assert_eq!(watch.see(&starting, at(91)), None);
        assert_eq!(watch.took, None);
    }
}
