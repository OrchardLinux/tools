//! What follows from the facts: which helper and which way of starting fit
//! a device, which one is taken, and what the Found screen and the Options
//! offer. Each rule is here once; the reducer and the screens both ask it.
//!
//! Where a route works is the device's own data ([`Routes`], from orchard's
//! `routes.toml`): nothing here names a chip or a version.
use crate::{Access, App, Device, Helper, OsVersion, Routes, Start, UsbMode, Version};

/// Whether the installer can't take a device out of this mode by itself:
/// the user restarts it.
pub fn user_restarts(mode: UsbMode) -> bool {
    matches!(mode, UsbMode::Install | UsbMode::Installed | UsbMode::Pongo | UsbMode::M1n1)
}

/// iOS and iPadOS 15.0: what the version question asks about.
const FIFTEEN: Version = Version(15, 0, 0);
/// The answer "12 to 14" spans these: 12.0 up to the last 14.
const TWELVE: Version = Version(12, 0, 0);
const FOURTEEN: Version = Version(14, 0, 0);

/// Whether a helper works on a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Yes,
    /// The chip fits and the version may: it is checked once iOS runs.
    Later,
    No,
}

/// The Palera1n release a start uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Palera1n {
    /// 3.0 beta 4.
    #[default]
    Three,
    /// 2.4.
    Two,
}

/// Which Orchard the device gets: its kernel, boot files, board data and
/// install tools, all from one build of orchard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Orchard {
    /// The newest dev build: every change merged into the mains of orchard,
    /// linux and m1n1. The device keeps following dev with its updates.
    #[default]
    Dev,
    /// orchard's newest release; the device follows the releases.
    Latest,
    /// One release (`v0.3.25`), from the command line only.
    Version(String),
}

impl Orchard {
    /// `dev`, `latest` or a release tag (`v0.3.25`, `0.3.25`).
    pub fn parse(text: &str) -> Option<Orchard> {
        match text.trim() {
            "dev" => Some(Orchard::Dev),
            "latest" => Some(Orchard::Latest),
            other => {
                let version = other.strip_prefix('v').unwrap_or(other);
                let plain = !version.is_empty() && version.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
                plain.then(|| Orchard::Version(format!("v{version}")))
            }
        }
    }

    /// The word `parse` reads back.
    pub fn name(&self) -> &str {
        match self {
            Orchard::Dev => "dev",
            Orchard::Latest => "latest",
            Orchard::Version(tag) => tag,
        }
    }
}

/// What the user chose in the Options; `None` leaves a choice to the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub helper: Option<Helper>,
    pub start: Option<Start>,
    pub palera1n: Palera1n,
    /// Seconds after which a device that dropped off USB has its port reset;
    /// None: never. Linux only.
    pub port_reset: Option<u8>,
    /// Linux only.
    pub busy_cpu: bool,
    /// Bring the device into DFU mode and start nothing there (`orchard dfu
    /// enter`, as palera1n -D).
    pub stop_in_dfu: bool,
    /// A device running its installed system is restarted straight into
    /// recovery mode, as `orchard dfu enter` does, and the run goes on from
    /// there (`orchard launch --entry`); else it is left running.
    pub restart_linux: bool,
    /// The Orchard the device gets: the dev builds unless the command line
    /// says otherwise (the system's channel decides; nothing in the window).
    pub orchard: Orchard,
    /// A device that enters kDFU from its own jailbroken iOS is taken there
    /// by the installer (kloader over SSH); off, the user does it.
    pub kloader: bool,
    /// "Skip recovery", in the Options of a screen whose button restarts
    /// the device into recovery mode: that button leads to the buttons'
    /// steps into DFU mode straight from iOS instead. It belongs to that
    /// one screen and goes when the screen does (`step`).
    pub skip_recovery: bool,
    /// Every restart into recovery mode waits on the round's screen for
    /// Start, also after a button elsewhere: the command line, where
    /// running the command is no press for it (it asks for Enter). Not a
    /// choice in the Options; SetOptions keeps it.
    pub wait_for_start: bool,
    /// A device waiting in m1n1's proxy is installed from there: the
    /// install system goes through the proxy, with no boot route and no
    /// DFU round. The command line only for now (the installer app asks
    /// for a restart there); not a choice in the Options either. (The
    /// launcher's side of the proxy is [`Options::leaves_proxy`].)
    pub from_proxy: bool,
    /// The run only makes room (`orchard resize`): no system is installed.
    /// The split has no least size for one and no "Use the whole iPad",
    /// nothing skips it, and once it is done the device restarts into its
    /// own system and the run ends. The program's, not a choice in the
    /// Options; SetOptions keeps it.
    pub only_room: bool,
    /// A running Linux of ours that wants its user's password before it
    /// restarts into recovery mode is asked for it in the flow
    /// (`Flow::linux_password`), and one that refuses leaves the round to
    /// the buttons. Off, such a restart just fails with its reason, as it
    /// did. The program's (the command line asks); SetOptions keeps it.
    pub asks_linux_password: bool,
    /// The helper taken when none is chosen is the first of
    /// [`helper_choices`], also where the data marks it as taken only by
    /// name (the ramdisk route): what the command line recommends. Off, the
    /// data's default ([`default_helper`]), as the window has it. The
    /// program's; SetOptions keeps it.
    pub recommend_named: bool,
    /// On the A11, Continue towards palera1n's or the ramdisk's start of
    /// the helper asks first whether a passcode was set since the last
    /// restore (`Flow::confirming_a11`, [`crate::Event::ConfirmA11`]): the
    /// phone doesn't tell, and its iOS may not start again where one was.
    /// The program's (the command line asks); SetOptions keeps it.
    pub asks_passcode_history: bool,
    /// The storage is settled before the device leaves its system (the
    /// command line): Found offers erasing the device's own system
    /// ([`FoundView::can_erase`]), a running Linux of ours has its storage
    /// read (`Flow::storage`), and what was agreed there is held against
    /// what the install system reads (`Flow::agreed`). Off, nothing is
    /// agreed before the install system (the window). The program's;
    /// SetOptions keeps it.
    pub settles_storage: bool,
    /// Quit on a round's screen with the device in recovery mode restarts
    /// it into its own system first ([`crate::Effect::RestartFromRecovery`]):
    /// the command line, whose run ends there. Off, Quit leaves it as it
    /// is (the window). The program's; SetOptions keeps it.
    pub leaves_recovery: bool,
    /// A device in iOS that doesn't say which one it is (locked when it
    /// was plugged in) and that this computer's usbmuxd gave up on is
    /// reconnected by software, so that nobody has to unplug it
    /// (`Flow::silent`, [`crate::Effect::Reconnect`]), and the person is
    /// asked to unlock it, or to replug it where that didn't bring it
    /// back. Off, such a device is only said not to respond, as in the
    /// window. The program's; SetOptions keeps it.
    pub reconnects: bool,
    /// The program has a picker for several devices ("Device", the command
    /// line): the flow settles on none while another device on USB has
    /// yet to say which one it is ([`crate::Flow::reading_devices`]), asks
    /// once with every device in it, and a device plugged in after one was
    /// settled on never takes the run from it. Off, several devices are
    /// the screen that asks to unplug all but one (the window). The
    /// program's; SetOptions keeps it.
    pub picks_device: bool,
    /// The launcher's run is at home in m1n1's proxy. A device found
    /// waiting there (an earlier start ended in it) has its entries read
    /// through the m1n1 that runs, in place of a restart by hand. And
    /// Quit where m1n1 holds the device in its proxy with the entries
    /// listed, or with nothing to start ("Choose what to start", "Nothing
    /// installed"), restarts it into its own system first
    /// ([`crate::Effect::LeaveProxy`]): the command line, whose run ends
    /// there. Off, Quit leaves it as it is (the window). The program's;
    /// SetOptions keeps it.
    pub leaves_proxy: bool,
    /// A file fetched ahead that fails while no step waits for it says
    /// nothing: it is fetched again once a step does wait for it, and only
    /// a failure then is the person's (`Flow::waited_failure`). The command
    /// line, whose run an error ends. Off, every failed file shows at once
    /// with Try again (`Flow::failed_asset`, the window); the ramdisk
    /// route's files are quiet in every program. The program's; SetOptions
    /// keeps it.
    pub quiet_fetches: bool,
}

impl Options {
    /// What is the program's and no choice in the Options, taken over from
    /// `before`: how it asks, what it starts from and what it is for.
    pub fn keep_program(&mut self, before: &Options) {
        self.wait_for_start = before.wait_for_start;
        self.from_proxy = before.from_proxy;
        self.only_room = before.only_room;
        self.asks_linux_password = before.asks_linux_password;
        self.recommend_named = before.recommend_named;
        self.asks_passcode_history = before.asks_passcode_history;
        self.settles_storage = before.settles_storage;
        self.leaves_recovery = before.leaves_recovery;
        self.reconnects = before.reconnects;
        self.picks_device = before.picks_device;
        self.leaves_proxy = before.leaves_proxy;
        self.quiet_fetches = before.quiet_fetches;
    }
}

impl Default for Options {
    fn default() -> Self {
        Options { helper: None, start: None, palera1n: Palera1n::Three, port_reset: Some(10), busy_cpu: false, stop_in_dfu: false, restart_linux: false, orchard: Orchard::Dev, kloader: true, skip_recovery: false, wait_for_start: false, from_proxy: false, only_room: false, asks_linux_password: false, recommend_named: false, asks_passcode_history: false, settles_storage: false, leaves_recovery: false, reconnects: false, picks_device: false, leaves_proxy: false, quiet_fetches: false }
    }
}

/// The choices "Reset USB port after" offers: palera1n gives up after 20 s,
/// so a longer wait leaves the reset no time to work.
pub const PORT_RESETS: [Option<u8>; 4] = [None, Some(5), Some(10), Some(15)];

impl Access {
    fn fit(&self, os: OsVersion) -> Fit {
        let within = |v: Version, (from, to): &(Version, Option<Version>)| v >= *from && to.is_none_or(|to| v <= to);
        match os {
            OsVersion::Exact(v) => {
                if self.versions.iter().any(|r| within(v, r)) {
                    Fit::Yes
                } else {
                    Fit::No
                }
            }
            // "12 to 14": a route that takes all of them; one that reaches
            // below 15 but not over all of it (up to 13, say) may:
            // it is checked once iOS runs.
            OsVersion::Below15 => {
                if self.versions.iter().any(|(from, to)| *from <= TWELVE && to.is_none_or(|to| to >= FOURTEEN)) {
                    Fit::Yes
                } else if self.versions.iter().any(|(from, _)| *from < FIFTEEN) {
                    Fit::Later
                } else {
                    Fit::No
                }
            }
            // "15 or later" (also what an unanswered question stands at): a
            // route open at the top takes any of them; one with an end needs
            // the exact version.
            OsVersion::AtLeast15 | OsVersion::Unknown => {
                let reaching: Vec<_> = self.versions.iter().filter(|(_, to)| to.is_none_or(|to| to >= FIFTEEN)).collect();
                match reaching.as_slice() {
                    // Unanswered, on a chip whose routes all end below 15
                    // (the A7: checkra1n alone): the version may still fit,
                    // so the question is asked rather than the device turned
                    // away before it can be.
                    [] if os == OsVersion::Unknown && !self.versions.is_empty() => Fit::Later,
                    [] => Fit::No,
                    ranges if ranges.iter().any(|(_, to)| to.is_none()) => Fit::Yes,
                    _ => Fit::Later,
                }
            }
        }
    }
}

impl Routes {
    /// Whether the installer gets the device from DFU mode into a loader by
    /// itself. Where it doesn't, the user brings the device into pwned DFU
    /// mode with a board of their own.
    pub fn needs_pwned(&self) -> bool {
        !self.boot.is_empty() && !self.boot.iter().any(|s| matches!(s, Start::Palera1n | Start::Checkra1n))
    }
}

/// Whether the installer takes `device`, running iOS (`mode`), into kDFU
/// itself: its board enters kDFU from its own jailbroken iOS, the iBSS
/// route starts it from there, and the Options allow it.
pub fn kdfu_from_ios(options: &Options, device: &Device, mode: UsbMode) -> bool {
    mode == UsbMode::Normal && options.kloader && device.routes.kdfu && device.routes.boot.contains(&Start::Ibss)
}

/// Whether `device` can take a system on its whole disk, iPadOS erased
/// ("Use the whole iPad instead", 8.1 to 8.21): only where iBSS starts it,
/// since palera1n and checkra1n start nothing once iPadOS is gone (orchard#714:
/// 0 of 10 starts without it, iBSS the first time). On A12 and A13 the
/// user's usbliter8 board takes it into the boot ROM on its usual path
/// (untested without iPadOS). Not on the 32-bit boards, whose disk is LwVM
/// with no writer for the whole of it yet (orchard#610).
pub fn whole_ipad(device: &Device) -> bool {
    device.routes.boot.contains(&Start::Ibss) && !device.arm
}

/// Whether the launcher starts `device`, found in recovery mode, with iBSS
/// by itself: a device whose iPadOS was erased comes up in recovery mode on
/// every start, and only iBSS starts it then. iBSS starts a device that
/// still has iPadOS just as well, so recovery mode is all the device needs
/// to say. A board's usbliter8 path (A12, A13) goes on as it does; a start
/// the user chose stays.
pub fn starts_from_recovery_with_ibss(options: &Options, device: &Device, mode: UsbMode) -> bool {
    mode == UsbMode::Recovery && options.start.is_none() && whole_ipad(device) && !device.routes.needs_pwned()
}

/// Whether `helper` works on `device`, by its chip and what is known of its
/// version.
pub fn helper_fit(device: &Device, helper: Helper) -> Fit {
    device.routes.access.iter().find(|a| a.helper == helper).map_or(Fit::No, |a| a.fit(device.os))
}

/// The helper taken when none is chosen: the first that fits, in the data's
/// order; else the first that may. A route the data marks as taken only by
/// name (routes.toml: `named`) is never among them. On the A11, Dopamine goes
/// first where it fits: it works whatever the phone's passcode history, while
/// palera1n and the ramdisk route work there only if no passcode was set
/// since the last restore, which the phone doesn't tell (tools#129).
pub fn default_helper(device: &Device) -> Option<Helper> {
    if device.a11 && helper_fit(device, Helper::Dopamine) == Fit::Yes {
        return Some(Helper::Dopamine);
    }
    let fits = |want: Fit| device.routes.access.iter().find(|a| !a.named && a.fit(device.os) == want).map(|a| a.helper);
    fits(Fit::Yes).or_else(|| fits(Fit::Later))
}

/// The helpers that can make room on `device`, the recommended one first:
/// the ramdisk route wherever it fits, except on the A11, where the data's
/// default goes first ([`default_helper`]) and the ramdisk route is offered
/// last though the data doesn't list it there (it asks about the passcode
/// before it starts, [`Options::asks_passcode_history`]). The others follow
/// in the data's order. `runs`: the device's own system runs; an app
/// (Dopamine, Amethyst) is put on a running iOS only.
pub fn helper_choices(device: &Device, runs: bool) -> Vec<Helper> {
    let mut fitting: Vec<Helper> = device.routes.access.iter().map(|a| a.helper).filter(|h| helper_fit(device, *h) != Fit::No).collect();
    if device.a11 && !fitting.contains(&Helper::Ramdisk) {
        fitting.push(Helper::Ramdisk);
    }
    let first = match fitting.contains(&Helper::Ramdisk) && !device.a11 {
        true => Some(Helper::Ramdisk),
        false => default_helper(device),
    };
    if let Some(default) = first.filter(|d| fitting.contains(d)) {
        fitting.retain(|h| *h != default);
        fitting.insert(0, default);
    }
    if !runs {
        fitting.retain(|h| !h.is_app());
    }
    fitting
}

/// Whether a passcode set on `device` prevents palera1n from starting the
/// helper: on A11 (iPhone 8, 8 Plus, X) palera1n boots stock iOS while a
/// passcode or Face ID / Touch ID is set (tools#129). No effect on other chips.
/// The ramdisk route there is under the same condition: a program that
/// asks about the passcode's history ([`Options::asks_passcode_history`])
/// refuses it too while one is set.
pub fn passcode_blocks_palera1n(options: &Options, device: &Device) -> bool {
    let blocked = match helper(options, device) {
        Some(Helper::Palera1n) => true,
        Some(Helper::Ramdisk) => options.asks_passcode_history,
        _ => false,
    };
    device.a11 && device.passcode == Some(true) && blocked
}

/// Whether the helper in effect starts on `device` only where no passcode
/// was set since its last restore, which the device doesn't tell: palera1n
/// and the ramdisk route on the A11. A program that asks
/// ([`Options::asks_passcode_history`]) asks its owner before either starts.
pub fn asks_passcode_history(options: &Options, device: &Device) -> bool {
    options.asks_passcode_history && device.a11 && matches!(helper(options, device), Some(Helper::Palera1n | Helper::Ramdisk))
}

/// Plain guidance shown in both the CLI and the graphical installer when an
/// A11 device has a passcode set and palera1n is the chosen helper.
pub fn passcode_message(device: &Device) -> String {
    let ios16 = matches!(device.os, OsVersion::Exact(v) if v.0 >= 16);
    if ios16 {
        "palera1n can't start on this iPhone while a passcode or Face ID / Touch ID is set. Turn it off in Settings (Face ID / Touch ID & Passcode). On iOS 16 and later, palera1n also requires that no passcode has been set since the last restore.".to_owned()
    } else {
        "palera1n can't start on this iPhone while a passcode or Face ID / Touch ID is set. Turn it off in Settings (Face ID / Touch ID & Passcode).".to_owned()
    }
}

/// The helper a start of the split uses: the chosen one where it works,
/// else the default. For a program that recommends by [`helper_choices`]
/// ([`Options::recommend_named`]): any of those where chosen (the ramdisk
/// route on the A11, which the data doesn't list there), else their first.
pub fn helper(options: &Options, device: &Device) -> Option<Helper> {
    if options.recommend_named {
        let choices = helper_choices(device, true);
        return options.helper.filter(|h| choices.contains(h)).or_else(|| choices.first().copied());
    }
    options.helper.filter(|h| helper_fit(device, *h) != Fit::No).or_else(|| default_helper(device))
}

/// Whether `start` gets `device` going; from pwned DFU mode only iBSS does.
pub fn start_fits(device: &Device, start: Start, pwned: bool) -> bool {
    start_unavailable(device, start, pwned).is_none()
}

/// Why a choice in the Options can't be taken, for what its greyed choice says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// The device: it doesn't work on this model at all.
    Device,
    /// The version of iOS the device runs (or was said to run).
    Version,
    /// Pwned DFU mode, where only iBSS starts it.
    PwnedDfu,
}

/// Why `helper` can't split `device`'s storage, if it can't.
pub fn helper_unavailable(device: &Device, helper: Helper) -> Option<Unavailable> {
    match device.routes.access.iter().find(|a| a.helper == helper) {
        None => Some(Unavailable::Device),
        Some(a) if a.fit(device.os) == Fit::No => Some(Unavailable::Version),
        Some(_) => None,
    }
}

/// Why `start` can't get `device` going, if it can't.
pub fn start_unavailable(device: &Device, start: Start, pwned: bool) -> Option<Unavailable> {
    if !device.routes.boot.contains(&start) {
        Some(Unavailable::Device)
    } else if pwned && start != Start::Ibss {
        Some(Unavailable::PwnedDfu)
    } else {
        None
    }
}

/// The way a start of the install system or of an installed system goes.
pub fn start(options: &Options, device: &Device, pwned: bool) -> Option<Start> {
    options
        .start
        .filter(|s| start_fits(device, *s, pwned))
        .or_else(|| device.routes.boot.iter().copied().find(|s| start_fits(device, *s, pwned)))
}

/// What the Found screen says comes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// "Your iPad restarts and the installer walks you through the next
    /// steps to split the storage…"
    RoomAfterRestart,
    /// "The installer starts a helper app on your iPad to split the storage…"
    RoomWithHelperApp,
    /// In recovery mode: "The installer walks you through the next steps…"
    RoomGuided,
    /// In DFU mode: "The installer starts your iPad to split the storage…"
    RoomFromDfu,
    /// In pwned DFU mode: "Next, install…"
    Install,
    /// The launcher: "Next, start the installed system".
    StartSystem,
    /// "Next, restart it normally", with the model's buttons.
    RestartNormally,
    /// "Linux is running. To install again, shut down Linux and start your
    /// iPad normally."
    LinuxRunning,
    /// `orchard dfu enter` on Orchard Linux: show the model's buttons and
    /// wait in DFU mode. Linux can't restart into DFU, so the buttons do it.
    LinuxSteps,
    /// No helper works on this version: "This iOS version isn't supported yet".
    VersionUnsupported,
    /// A11 + palera1n with a passcode set: palera1n would boot stock iOS and
    /// wait forever (tools#129).
    PasscodeBlocksPalera1n,
}

/// Which Options a screen opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsFor {
    /// "Start the resize helper with".
    Helper,
    /// "Start <system> with".
    Start,
}

/// The Found screen for a device in a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoundView {
    pub next: Next,
    /// "Which iPadOS is on it?"
    pub version_question: bool,
    /// "Starting Omarchy on this iPhone needs usbliter8".
    pub board_notice: bool,
    pub can_continue: bool,
    pub can_skip: bool,
    /// "Make room first", in pwned DFU mode.
    pub can_make_room: bool,
    /// "Erase iPadOS": the device's own system goes for the new one, asked
    /// here, before the device leaves it ([`Options::settles_storage`]).
    pub can_erase: bool,
    pub options: Option<OptionsFor>,
}

impl FoundView {
    /// Whether an install into a disk file (`disk`) goes on (Skip) though no
    /// helper fits: nothing on the device is resized (tools#438).
    pub fn disk_goes_on(&self, disk: bool) -> bool {
        disk && self.next == Next::VersionUnsupported
    }
}

/// Why nothing makes room on `device`, written for an iPad.
pub fn no_room_text(device: &Device) -> String {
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
    match ranges.is_empty() {
        true => "iPadOS on this iPad can't be resized.".to_owned(),
        false => format!("Making room on this iPad needs iPadOS {}.", ranges.join(" or ")),
    }
}

/// `restart`: the user was asked to restart the device normally (for a
/// helper that needs iOS running, from a mode the installer can't leave).
pub fn found(app: App, options: &Options, device: &Device, mode: UsbMode, restart: bool) -> FoundView {
    // A board's notice is for devices a board of the user's enters; one
    // entered from its own iOS needs none.
    let needs_pwned = device.routes.needs_pwned();
    let board = needs_pwned && !device.routes.kdfu;
    let exact = matches!(device.os, OsVersion::Exact(_));
    let waiting = |next| FoundView {
        next,
        version_question: false,
        board_notice: board && mode != UsbMode::PwnedDfu && next == Next::RestartNormally,
        can_continue: false,
        can_skip: false,
        can_make_room: false,
        can_erase: false,
        options: None,
    };
    let acting = |next, kind| FoundView { next, can_continue: true, options: Some(kind), board_notice: board && mode != UsbMode::PwnedDfu, ..waiting(next) };
    if restart {
        return waiting(Next::RestartNormally);
    }
    // The storage is settled before the device leaves its system: its own
    // system can go for the new one where the board starts without it.
    let settles = app == App::Installer && options.settles_storage && !options.stop_in_dfu;
    let erase = settles && !options.only_room && whole_ipad(device) && !device.whole_device;
    // A run that only makes room installs nothing: where Continue would
    // install (pwned DFU mode, m1n1's proxy, kDFU from iOS), the device is
    // restarted into its own system for the helper instead.
    let room_only = app == App::Installer && options.only_room;
    match mode {
        UsbMode::PwnedDfu | UsbMode::M1n1 if room_only => FoundView { can_make_room: mode == UsbMode::PwnedDfu || (options.from_proxy && !device.arm), ..waiting(Next::RestartNormally) },
        UsbMode::Normal if room_only && kdfu_from_ios(options, device, mode) && helper(options, device).is_none() => waiting(Next::VersionUnsupported),
        // A running Linux of ours, for a program that settles the storage
        // there and restarts it: make room (Continue), install on the
        // storage as it lists it (Skip), or erase the device's own system.
        UsbMode::Installed if settles && options.restart_linux => {
            FoundView { can_continue: helper(options, device).is_some(), can_skip: !options.only_room, can_erase: erase, options: Some(OptionsFor::Helper), ..waiting(Next::LinuxSteps) }
        }
        // `orchard dfu enter` restarts a RAM payload or an installed system
        // into recovery mode, with the button steps where that fails; so
        // does a launch of another entry (`orchard launch --entry`).
        UsbMode::Installed if options.stop_in_dfu || options.restart_linux => FoundView { can_continue: true, ..waiting(Next::LinuxSteps) },
        UsbMode::Install if options.stop_in_dfu => waiting(Next::LinuxSteps),
        UsbMode::Installed | UsbMode::Install => waiting(Next::LinuxRunning),
        // Left in Pongo by an earlier start: the launcher sends m1n1 there
        // and goes on, as from DFU mode (tools#164). It is past the boot
        // ROM, so no board of the user's is needed for it.
        UsbMode::Pongo if app == App::Launcher && !options.stop_in_dfu => FoundView { board_notice: false, ..acting(Next::StartSystem, OptionsFor::Start) },
        // Waiting in m1n1's proxy: the install goes on from there, as from
        // pwned DFU mode (Options::from_proxy). A 64-bit board's only: the
        // 32-bit m1n1 starts Linux only from what is packed behind it.
        UsbMode::M1n1 if app == App::Installer && options.from_proxy && !device.arm => FoundView { can_make_room: true, can_erase: erase, board_notice: false, ..acting(Next::Install, OptionsFor::Start) },
        // Waiting in m1n1's proxy, where an earlier start ended: the
        // launcher reads what is installed from there and starts it.
        UsbMode::M1n1 if app == App::Launcher && options.leaves_proxy && !options.stop_in_dfu => FoundView { board_notice: false, ..acting(Next::StartSystem, OptionsFor::Start) },
        UsbMode::Pongo | UsbMode::M1n1 => waiting(Next::RestartNormally),
        // Nothing of ours starts from plain DFU mode here.
        UsbMode::Dfu if needs_pwned => waiting(Next::RestartNormally),
        UsbMode::PwnedDfu if app == App::Launcher => acting(Next::StartSystem, OptionsFor::Start),
        UsbMode::PwnedDfu => FoundView { can_make_room: true, can_erase: erase, ..acting(Next::Install, OptionsFor::Start) },
        _ if app == App::Launcher => acting(Next::StartSystem, OptionsFor::Start),
        // Its own iOS takes it into kDFU, and the install follows; making
        // room first is for a helper that works on it.
        UsbMode::Normal if kdfu_from_ios(options, device, mode) && helper(options, device).is_none() => acting(Next::Install, OptionsFor::Start),
        // In recovery mode nothing of ours starts it, but its own iOS would:
        // it is restarted first.
        UsbMode::Recovery if !room_only && kdfu_from_ios(options, device, UsbMode::Normal) && helper(options, device).is_none() => {
            FoundView { can_skip: settles, can_erase: erase, ..waiting(Next::RestartNormally) }
        }
        mode => {
            // Nothing makes room on it: it can still be installed on as it
            // is, or with its own system erased, where the program asks.
            let Some(helper) = helper(options, device) else { return FoundView { can_skip: settles && !options.only_room, can_erase: erase, ..waiting(Next::VersionUnsupported) } };
            if passcode_blocks_palera1n(options, device) {
                return FoundView {
                    options: Some(OptionsFor::Helper),
                    ..waiting(Next::PasscodeBlocksPalera1n)
                };
            }
            let next = match (mode, helper) {
                (UsbMode::Normal, h) if h.is_app() => Next::RoomWithHelperApp,
                (UsbMode::Normal, _) => Next::RoomAfterRestart,
                (UsbMode::Recovery, _) => Next::RoomGuided,
                _ => Next::RoomFromDfu,
            };
            // Skipping leads into the install: not where the run only makes room.
            FoundView { version_question: !exact && matches!(mode, UsbMode::Dfu | UsbMode::Recovery), can_skip: !options.only_room, can_erase: erase, ..acting(next, OptionsFor::Helper) }
        }
    }
}

/// A row of the Storage question: the same four, in this order, on every
/// device and in every mode ([`crate::Flow::storage_choices`]). One that
/// can't be taken there is greyed where it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// The device's own system gives up space.
    Split,
    /// The device's own system goes for the new one.
    Erase,
    /// A disk file on this computer: nothing on the device is written.
    DiskFile,
    /// The storage as it is: into the space split off before.
    Skip,
}

/// The Storage question's rows, in their order.
pub const STORAGE: [Storage; 4] = [Storage::Split, Storage::Erase, Storage::DiskFile, Storage::Skip];

/// One choice in a row of the Options, or of the Storage question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice<T> {
    pub value: T,
    pub selected: bool,
    /// False: greyed, with why ([`Choice::why`]).
    pub available: bool,
    /// Why it is greyed.
    pub why: Option<Unavailable>,
}

/// The Options dialog. Rows never go away: one that doesn't apply is
/// disabled where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionsView {
    pub helpers: Vec<Choice<Helper>>,
    pub starts: Vec<Choice<Start>>,
    pub palera1n_enabled: bool,
    /// False on macOS: the row is not there.
    pub port_reset_shown: bool,
    pub port_reset_enabled: bool,
    pub busy_cpu_shown: bool,
    pub busy_cpu_enabled: bool,
}

/// `pwned`: the device is in pwned DFU mode now. `linux`: this computer.
pub fn options(kind: OptionsFor, options: &Options, device: &Device, pwned: bool, linux: bool) -> OptionsView {
    let taken_helper = helper(options, device);
    let taken_start = start(options, device, pwned);
    let helpers = [Helper::Dopamine, Helper::Amethyst, Helper::Palera1n, Helper::Checkra1n, Helper::Ramdisk]
        .into_iter()
        .map(|h| {
            let why = helper_unavailable(device, h);
            Choice { value: h, selected: taken_helper == Some(h), available: why.is_none(), why }
        })
        .collect();
    // The device's own routes in the data's order, its default (highlighted
    // until another is chosen) first; then those it doesn't take, greyed.
    let starts = device
        .routes
        .boot
        .iter()
        .copied()
        .chain([Start::Ibss, Start::Palera1n, Start::Checkra1n].into_iter().filter(|s| !device.routes.boot.contains(s)))
        .map(|s| {
            let why = start_unavailable(device, s, pwned);
            Choice { value: s, selected: taken_start == Some(s), available: why.is_none(), why }
        })
        .collect();
    let (palera1n, through_dfu) = match kind {
        OptionsFor::Helper => (taken_helper == Some(Helper::Palera1n), matches!(taken_helper, Some(Helper::Palera1n | Helper::Checkra1n | Helper::Ramdisk))),
        OptionsFor::Start => (taken_start == Some(Start::Palera1n), taken_start.is_some()),
    };
    OptionsView {
        helpers,
        starts,
        palera1n_enabled: palera1n,
        port_reset_shown: linux,
        // Both Linux rows go with every tool through DFU mode.
        port_reset_enabled: through_dfu,
        busy_cpu_shown: linux,
        busy_cpu_enabled: through_dfu,
    }
}
