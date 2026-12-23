//! Everything the window shows, derived from the state and nothing else.
//!
//! The app animates the difference between two views: a new screen slides the
//! text column, a new model slides the device carousel, a hidden device slides
//! out, and screen, glyph and tint changes cross-fade on the persistent device.
use crate::{rules, App, Link, Model, Sequence, State, UsbMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Off,
    Lit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    None,
    Check,
    Spinner,
    /// Only while a system is starting.
    Wordmark,
    Sad,
    Unplugged,
    Alert,
    Usb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Neutral,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceView {
    /// False when the content needs the full width (the storage slider).
    pub visible: bool,
    pub model: Model,
    pub screen: Screen,
    pub glyph: Glyph,
    pub tint: Tint,
    /// The buttons of this sequence are highlighted: the user has to press them.
    pub buttons: Option<Sequence>,
    /// The app is waiting for the device to show up.
    pub rings: bool,
    /// The no-Home-button tab before a device is known: an iPhone with a
    /// Home button drawn in front of the iPad, both taking these steps.
    pub pair: bool,
    /// The power cord is highlighted: it goes out and back in (the Apple TV
    /// 4K's way into DFU mode where tvOS can't be reached, 5.22).
    pub cord: bool,
    /// The device opened, its board drawn with the points to connect (the
    /// Fire TV Stick's way into download mode, 5.23).
    pub open: bool,
}

/// Which screen design the state shows; the text column's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKind {
    Welcome,
    /// "Connect your device".
    Connect,
    Several,
    Unsupported,
    // In the order the flow goes (the window slides a later screen in from
    // the right): the one app's Found, then "Choose a system", then Found
    // as the installer's ("Make room").
    /// The one app's Found: Install, or Start a system.
    InstallOrStart,
    /// The one app's "Choose a system": which system to install, and its
    /// channel.
    ChooseSystem,
    /// One screen for every mode a device is found in; what it says comes
    /// from [`rules::found`].
    Found,
    SkipConfirmation,
    /// No helper works on the version the device runs.
    VersionUnsupported,
    UsbAccess,
    /// The restart out of recovery mode into iOS.
    Restarting,
    HelperInstalling,
    HelperSignIn,
    HelperCode,
    HelperInstallFailed,
    HelperSteps,
    WaitingForIpados,
    ChooseSplit,
    ChooseSplitLittleRoom,
    ChooseSplitNoRoom,
    Splitting,
    SplittingReopened,
    Reconnect,
    SplitDone,
    /// 8.16 / 8.17: the split a restart interrupted, by the helper in effect.
    SplitInterrupted,
    /// 8.19 / 8.19b: stopped after restarts at the same step.
    SplitStopped,
    /// A round into DFU mode: the device restarting into recovery mode,
    /// then the guided run from there.
    DfuAgain,
    /// The user brings the device into pwned DFU mode.
    WaitPwned,
    /// 5.23: the steps into a boot ROM's download mode, waiting for it.
    DownloadSteps,
    /// The installer takes the device from its own iOS into kDFU (kloader).
    EnteringKdfu,
    /// The same, when it didn't get there: why, and Try again.
    KdfuFailed,
    /// iOS's root password, for the sign-in over the cable.
    KdfuPassword,
    CreateAccount,
    ConfirmErase,
    NotPrepared,
    Installing,
    InstallFailed,
    Starting,
    Launching,
    ChooseEntry,
    NothingInstalled,
}

/// What the window shows for `flow`: Welcome until Get started, the "more
/// than one device" screen while the installer refuses to go on because of
/// other devices on USB (Flow::refusing), else the state's screen.
pub fn view_flow(app: App, flow: &crate::Flow) -> (DeviceView, ScreenKind) {
    if flow.welcome {
        let (device, _) = view(app, &State::Connect);
        return (device, ScreenKind::Welcome);
    }
    if flow.refusing() {
        return view(app, &State::Several { devices: Vec::new() });
    }
    let app = flow.app_for(app);
    if flow.asks_install_or_start() {
        if let State::Found { device, confirm_skip: false, restart: false, .. } = &flow.state {
            if device.support != crate::Support::Unsupported {
                let (device, _) = view_with(app, &flow.options, &flow.state);
                return (device, ScreenKind::InstallOrStart);
            }
        }
    }
    let (mut device, mut kind) = view_with(app, &flow.options, &flow.state);
    // The split screen against the space the chosen system needs.
    if let State::ChooseSplit { layout, .. } = &flow.state {
        kind = split_kind(layout, &flow.space);
    }
    // tvOS couldn't be reached: the power cord out and back in (5.22),
    // waiting for DFU mode, until a run from recovery mode takes over.
    if flow.power_cord && matches!(flow.state, State::DfuAgain { recovery: None, seen: None | Some(UsbMode::Normal), .. }) {
        device = DeviceView { cord: true, rings: true, buttons: None, ..device };
    }
    // The one app's Make room: the device was found two screens ago; the
    // check confirms only that (Found), so here it is lit with nothing on
    // it, as on "Choose a system".
    if flow.one_app && flow.app == Some(App::Installer) && matches!(kind, ScreenKind::Found | ScreenKind::SkipConfirmation) {
        if let State::Found { device: d, mode, restart, .. } = &flow.state {
            let next = rules::found(app, &flow.options, d, *mode, *restart).next;
            if matches!(next, rules::Next::RoomAfterRestart | rules::Next::RoomWithHelperApp | rules::Next::RoomGuided | rules::Next::RoomFromDfu) {
                device.glyph = Glyph::None;
            }
        }
    }
    (device, kind)
}

/// The split screen: no room below the system's minimum, little room below
/// [`crate::RECOMMENDED_OMARCHY_GB`].
fn split_kind(layout: &crate::Layout, space: &crate::Space) -> ScreenKind {
    let max = layout.max_omarchy_gb();
    if max < space.minimum_gb() {
        ScreenKind::ChooseSplitNoRoom
    } else if max < crate::RECOMMENDED_OMARCHY_GB {
        ScreenKind::ChooseSplitLittleRoom
    } else {
        ScreenKind::ChooseSplit
    }
}

/// [`view_with`] with the Options as they start.
pub fn view(app: App, state: &State) -> (DeviceView, ScreenKind) {
    view_with(app, &rules::Options::default(), state)
}

pub fn view_with(app: App, options: &rules::Options, state: &State) -> (DeviceView, ScreenKind) {
    let (device, kind) = view_state(app, options, state);
    // An Apple TV and a Fire TV Stick have no screen: no glyph and no lit
    // screen on their drawings, only the states their outlines, buttons and
    // cables show (Device states · Apple TV, · Fire TV Stick in
    // installer-app.pen).
    if !device.model.has_screen() {
        return (DeviceView { glyph: Glyph::None, screen: Screen::Off, ..device }, kind);
    }
    (device, kind)
}

fn view_state(app: App, options: &rules::Options, state: &State) -> (DeviceView, ScreenKind) {
    use Glyph as G;
    use State as S;
    let model = |s: &State| s.device().map(|d| d.model);
    let off = |m: Model| DeviceView {
        visible: true,
        model: m,
        screen: Screen::Off,
        glyph: G::None,
        tint: Tint::Neutral,
        buttons: None,
        rings: false,
        pair: false,
        cord: false,
        open: false,
    };
    let lit = |m: Model, glyph: Glyph| DeviceView { screen: Screen::Lit, glyph, ..off(m) };
    let error = |m: Model, glyph: Glyph| DeviceView { tint: Tint::Error, glyph, ..off(m) };
    let waiting = |m: Model, seq: Sequence| DeviceView { buttons: Some(seq), rings: true, ..off(m) };
    let m = model(state).unwrap_or(Model::IpadHome);

    match state {
        // No device yet: the cable, not a drawing of one.
        S::Connect => (DeviceView { visible: false, ..off(Model::IpadHome) }, ScreenKind::Connect),
        S::Several { .. } => (DeviceView { visible: false, ..off(Model::IpadHome) }, ScreenKind::Several),
        S::Unsupported { .. } => (DeviceView { glyph: G::Sad, ..off(m) }, ScreenKind::Unsupported),
        S::Found { device, mode, confirm_skip, restart } => {
            if *confirm_skip {
                return (lit(m, G::Check), ScreenKind::SkipConfirmation);
            }
            match rules::found(app, options, device, *mode, *restart).next {
                rules::Next::VersionUnsupported => (DeviceView { glyph: G::Sad, ..off(m) }, ScreenKind::VersionUnsupported),
                _ => (lit(m, G::Check), ScreenKind::Found),
            }
        }
        S::UsbAccessNeeded => (DeviceView { glyph: G::Usb, ..off(Model::IpadHome) }, ScreenKind::UsbAccess),
        S::Restarting { .. } => (lit(m, G::Spinner), ScreenKind::Restarting),
        S::HelperInstalling { .. } => (lit(m, G::Spinner), ScreenKind::HelperInstalling),
        S::HelperSignIn { .. } => (lit(m, G::Check), ScreenKind::HelperSignIn),
        S::HelperCode { .. } => (lit(m, G::Check), ScreenKind::HelperCode),
        S::HelperInstallFailed { .. } => (error(m, G::Alert), ScreenKind::HelperInstallFailed),
        // On, waiting for the user's taps on it.
        S::HelperSteps { .. } => (lit(m, G::None), ScreenKind::HelperSteps),
        S::WaitingForIpados { .. } => (lit(m, G::Spinner), ScreenKind::WaitingForIpados),
        S::ChooseSplit { layout, .. } => (DeviceView { visible: false, ..lit(m, G::None) }, split_kind(layout, &crate::Space::default())),
        S::Splitting { link: Link::Lost, reopened: false, .. } => {
            (DeviceView { rings: true, ..error(m, G::Unplugged) }, ScreenKind::Reconnect)
        }
        S::Splitting { reopened: true, .. } => (lit(m, G::Spinner), ScreenKind::SplittingReopened),
        S::Splitting { .. } => (lit(m, G::Spinner), ScreenKind::Splitting),
        S::SplitDone { .. } => (DeviceView { visible: false, ..lit(m, G::None) }, ScreenKind::SplitDone),
        // As Found: the device found running iPadOS, with what comes next.
        S::SplitInterrupted { .. } => (lit(m, G::Check), ScreenKind::SplitInterrupted),
        S::SplitStopped { .. } => (error(m, G::Alert), ScreenKind::SplitStopped),
        // In recovery mode: the guided run. Its waves only while it waits
        // for Start; the buttons' glow follows the run (the app's).
        S::DfuAgain { device, recovery: Some(run), .. } => {
            (DeviceView { rings: !run.phase.running(), ..waiting(m, device.sequence) }, ScreenKind::DfuAgain)
        }
        // Still in DFU mode after a start that didn't work: Start tries again.
        S::DfuAgain { device, seen: Some(UsbMode::Dfu), .. } => (waiting(m, device.sequence), ScreenKind::DfuAgain),
        // Running iOS, waiting for Start or DFU mode by hand: as in DFU mode.
        // or with Skip recovery for the buttons straight from iOS.
        S::DfuAgain { device, awaits_start: true, .. } | S::DfuAgain { device, by_hand: true, .. } => (waiting(m, device.sequence), ScreenKind::DfuAgain),
        // On its way into recovery mode: the steps are up already, the
        // device is busy.
        S::DfuAgain { .. } => (lit(m, G::Spinner), ScreenKind::DfuAgain),
        S::WaitPwned { .. } => (DeviceView { rings: true, ..off(m) }, ScreenKind::WaitPwned),
        // Opened, with nothing highlighted but the points (5.23).
        S::DownloadSteps { .. } => (DeviceView { open: true, ..off(m) }, ScreenKind::DownloadSteps),
        S::EnteringKdfu { problem: Some(_), .. } => (error(m, G::Alert), ScreenKind::KdfuFailed),
        // kloader leaves the screen dark until the iBSS runs.
        S::EnteringKdfu { left: true, .. } => (DeviceView { rings: true, ..off(m) }, ScreenKind::EnteringKdfu),
        S::EnteringKdfu { .. } => (lit(m, G::Spinner), ScreenKind::EnteringKdfu),
        S::KdfuPassword { .. } => (lit(m, G::Check), ScreenKind::KdfuPassword),
        // Busy while the install system starts; then just on, waiting for
        // the user (the form says when it's ready).
        S::CreateAccount { env: None, .. } => (lit(m, G::Spinner), ScreenKind::CreateAccount),
        S::CreateAccount { .. } => (lit(m, G::None), ScreenKind::CreateAccount),
        // A dialog over the account form: the device stays as it was (ready).
        S::ConfirmErase { .. } => (lit(m, G::None), ScreenKind::ConfirmErase),
        S::NotPrepared { .. } => (error(m, G::Alert), ScreenKind::NotPrepared),
        // Once the image verified the device needs no cable: no reconnect screen.
        S::Installing { link: Link::Lost, streamed: false, .. } => {
            (DeviceView { rings: true, ..error(m, G::Unplugged) }, ScreenKind::Reconnect)
        }
        S::Installing { .. } => (lit(m, G::Spinner), ScreenKind::Installing),
        S::InstallFailed { .. } => (error(m, G::Alert), ScreenKind::InstallFailed),
        // The launcher is neutral: no distro's wordmark, a check.
        S::Starting { .. } if app == App::Launcher => (lit(m, G::Check), ScreenKind::Starting),
        S::Starting { .. } => (lit(m, G::Wordmark), ScreenKind::Starting),
        S::Launching { .. } => (lit(m, G::Spinner), ScreenKind::Launching),
        S::ChooseEntry { .. } => (lit(m, G::None), ScreenKind::ChooseEntry),
        S::NothingInstalled { .. } => (off(m), ScreenKind::NothingInstalled),
        S::ChooseSystem { .. } => (lit(m, G::None), ScreenKind::ChooseSystem),
    }
}

