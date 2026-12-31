//! From recovery mode into DFU mode, guided (R.1–R.5 in installer-app.pen):
//! the user holds the buttons, and the installer restarts the device at the
//! right moment, so the hold takes seconds instead of the full combination.
//!
//! The run belongs to whichever state waits for DFU mode (waiting for DFU,
//! DFU mode again): it says how far the device is on its way there. What
//! follows DFU mode is that state's business, never the run's.
//!
//! Measured once, on an iPad 6 (J71b), by the recovery-dfu session: the
//! restart 2 s into the hold, both held 2 s more, DFU about 8 s after the
//! restart (6 s after Power was let go). Holding Home much longer is wrong:
//! Home held with a cable attached is itself the way into recovery. So the
//! hold ends after LET_GO; then the user lets go, and the installer waits,
//! with no buttons held, for what comes back: recovery or iPadOS, after up
//! to about 40 s of silence.
//!
//! The Apple TV (5.15–5.22) runs palera1n's timings (src/dfuhelper.c): the
//! Apple TV HD holds Menu and Play/Pause 2 s, the restart goes out, and both
//! stay held about 8 s more; the Apple TV 4K (1st generation) needs no
//! buttons: 2 s after Start the installer restarts it, and the diagnostics
//! cable brings it back in DFU mode by itself (its button pressed, if it has
//! one) within seconds.
use crate::{Device, Effect, Event, Sequence, UsbMode};
use std::time::Duration;

/// How far the run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The steps, waiting for Start (R.1). `again`: the last run ended in
    /// recovery mode (R.5). `problem`: why the installer couldn't talk to
    /// the device the last time, if that is how it ended.
    Ready { again: bool, problem: Option<String> },
    /// Start was clicked: a countdown before the hold (step 2).
    GetReady,
    /// Both buttons held; the installer restarts the device when it ends (step 3).
    Hold,
    /// The restart went out; both stay held (still step 3).
    Restarted,
    /// Power let go, Home held until DFU mode shows (step 4).
    LetGo,
    /// DFU mode didn't show while Home was held: the user lets go, and the
    /// installer waits for the device to come back (recovery or iPadOS).
    Waiting,
}

pub const GET_READY: Duration = Duration::from_secs(3);
pub const HOLD: Duration = Duration::from_secs(2);
pub const RESTARTED: Duration = Duration::from_secs(2);
/// Home alone: DFU showed 6 s after Power was let go; twice that.
pub const LET_GO: Duration = Duration::from_secs(12);
/// No buttons: a failed run can stay silent for about 40 s before it shows.
pub const WAITING: Duration = Duration::from_secs(40);
/// Apple TV HD: both held this long after the restart (palera1n's 8 s).
pub const KEEP_HOLDING: Duration = Duration::from_secs(8);
/// Apple TV 4K: DFU mode shows about 4 s after the restart (palera1n
/// waits 4 s); three times that before the run calls it a failure.
pub const CABLE_WAIT: Duration = Duration::from_secs(12);

/// How a device's run goes, from its DFU sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// iPads and iPhones: hold two buttons, then let go of Power (R.1–R.5).
    Buttons,
    /// Apple TV HD: hold Menu and Play/Pause on the remote throughout
    /// (5.15–5.18).
    Remote,
    /// Apple TV 4K (1st generation): no buttons, the cable does it (5.19–5.21).
    Cable,
}

pub fn way(sequence: Sequence) -> Way {
    match sequence {
        Sequence::MenuPlayPause => Way::Remote,
        Sequence::Cable => Way::Cable,
        Sequence::HomePower | Sequence::VolumeDownSide | Sequence::VolumeSequence => Way::Buttons,
    }
}

impl Phase {
    pub fn ready() -> Phase {
        Phase::Ready { again: false, problem: None }
    }

    /// The phase's timer for a run the `way` goes: its name, which changes
    /// with every phase, and how long it runs.
    pub fn timer(&self, way: Way) -> Option<(&'static str, Duration)> {
        match (self, way) {
            (Phase::Ready { .. }, _) => None,
            (Phase::GetReady, _) => Some(("recovery-get-ready", GET_READY)),
            (Phase::Hold, _) => Some(("recovery-hold", HOLD)),
            (Phase::Restarted, Way::Cable) => Some(("recovery-restarted", CABLE_WAIT)),
            (Phase::Restarted, _) => Some(("recovery-restarted", RESTARTED)),
            (Phase::LetGo, Way::Remote) => Some(("recovery-let-go", KEEP_HOLDING)),
            (Phase::LetGo, _) => Some(("recovery-let-go", LET_GO)),
            (Phase::Waiting, _) => Some(("recovery-waiting", WAITING)),
        }
    }

    /// Whether the device is expected off USB now (the restart went out).
    pub fn restarting(&self) -> bool {
        matches!(self, Phase::Restarted | Phase::LetGo | Phase::Waiting)
    }

    /// Whether a run is under way (Start was clicked).
    pub fn running(&self) -> bool {
        !matches!(self, Phase::Ready { .. })
    }

    /// The step row lit (0-based, as R.1i, 5.17 and 5.21 list them), if any.
    pub fn row(&self, way: Way) -> Option<usize> {
        match (self, way) {
            (Phase::Ready { .. } | Phase::Waiting, _) => None,
            // "Press the button on your cable, if it has one".
            (_, Way::Cable) => Some(1),
            (Phase::GetReady, _) => Some(1),
            (Phase::Hold | Phase::Restarted, _) => Some(2),
            (Phase::LetGo, _) => Some(3),
        }
    }
}

/// A run: the device it is for (kept while the restart takes it off USB)
/// and how far it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub device: Device,
    pub phase: Phase,
}

impl Run {
    pub fn way(&self) -> Way {
        way(self.device.sequence)
    }

    /// The run's timer.
    pub fn timer(&self) -> Option<(&'static str, Duration)> {
        self.phase.timer(self.way())
    }

    /// The step row lit, if any.
    pub fn row(&self) -> Option<usize> {
        self.phase.row(self.way())
    }

    /// Whether Stop can be pressed: until the restart goes out, for a run
    /// where buttons are held (the cable's has no Stop, 5.21).
    pub fn stoppable(&self) -> bool {
        self.way() != Way::Cable && matches!(self.phase, Phase::GetReady | Phase::Hold)
    }
}

/// The buttons of the run for a button layout: Home and Power, or Volume
/// Down and Power (the iPhone 7 and later have no Home button to hold), or
/// on the Siri Remote Menu and Play/Pause. The cable's run holds none.
pub fn buttons(sequence: Sequence) -> (&'static str, &'static str) {
    match sequence {
        Sequence::HomePower => ("Home", "Power"),
        Sequence::VolumeDownSide | Sequence::VolumeSequence => ("Volume Down", "Power"),
        Sequence::MenuPlayPause => ("Menu", "Play/Pause"),
        Sequence::Cable => ("", ""),
    }
}

/// The steps of a run, as words with the buttons named apart (the screens
/// colour them), and the duration shown before the step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Text(&'static str),
    Button(&'static str),
    /// "Click Start" in the window, "Press Enter to start" on the terminal.
    Start,
}

/// The step rows of a run of `sequence` (R.1i, 5.16, 5.20), the last
/// "Let go/Wait until this window changes".
pub fn rows(sequence: Sequence) -> Vec<(Vec<Part>, Option<&'static str>)> {
    use Part::*;
    let (hold, power) = buttons(sequence);
    match way(sequence) {
        Way::Buttons => vec![
            (vec![Start], None),
            (vec![Text("Get ready")], Some("3 s")),
            (vec![Text("Hold "), Button(hold), Text(" and "), Button(power)], Some("4 s")),
            (vec![Text("Let go of "), Button(power), Text(", keep holding "), Button(hold)], Some("12 s")),
            (vec![Text("Let go when this window changes")], None),
        ],
        Way::Remote => vec![
            (vec![Start], None),
            (vec![Text("Get ready")], Some("3 s")),
            (vec![Text("Hold "), Button(hold), Text(" and "), Button(power)], Some("2 s")),
            (vec![Text("Keep holding "), Button(hold), Text(" and "), Button(power)], Some("~8 s")),
            (vec![Text("Let go when this window changes")], None),
        ],
        Way::Cable => vec![
            (vec![Start], None),
            (vec![Text("Press the button on your "), Button("cable"), Text(", if it has one")], None),
            (vec![Text("Wait until this window changes")], None),
        ],
    }
}

/// Into DFU mode with the buttons straight from a running device, without
/// recovery mode ("Skip recovery"; the steps 1.2 showed for a connected
/// device): as long as the user holds each step, no restart by the
/// installer. The Apple TV 4K's are its power cord's.
pub fn by_hand_rows(sequence: Sequence) -> Vec<(Vec<Part>, Option<&'static str>)> {
    use Part::*;
    let let_go = (vec![Text("Let go when this window changes")], None);
    match sequence {
        Sequence::HomePower => vec![
            (vec![Text("Hold "), Button("Home"), Text(" and "), Button("Power"), Text(" together")], Some("~10 s")),
            (vec![Text("Let go of "), Button("Power"), Text(", keep holding "), Button("Home")], Some("~10 s")),
            let_go,
        ],
        Sequence::VolumeSequence => vec![
            (vec![Text("Press "), Button("Volume Up"), Text(", then "), Button("Volume Down")], None),
            (vec![Text("Hold "), Button("Power"), Text(" until the screen goes black")], Some("~10 s")),
            (vec![Text("Keep holding "), Button("Power"), Text(", also hold "), Button("Volume Down")], Some("~5 s")),
            (vec![Text("Let go of "), Button("Power"), Text(", keep holding "), Button("Volume Down")], Some("~10 s")),
            let_go,
        ],
        Sequence::VolumeDownSide => vec![
            (vec![Text("Hold "), Button("Volume Down"), Text(" and "), Button("Power"), Text(" together")], Some("~10 s")),
            (vec![Text("Let go of "), Button("Power"), Text(", keep holding "), Button("Volume Down")], Some("~10 s")),
            let_go,
        ],
        Sequence::MenuPlayPause => vec![
            (vec![Text("Hold "), Button("Menu"), Text(" and "), Button("TV"), Text(" until the light flashes")], Some("~6 s")),
            (vec![Text("Let go of "), Button("TV"), Text(", hold "), Button("Menu"), Text(" and "), Button("Play/Pause")], Some("~8 s")),
            let_go,
        ],
        Sequence::Cable => power_cord_rows(),
    }
}

/// A run with the buttons alone ([`by_hand_rows`]), counted down for a
/// program that asks for a key before it begins (the command line): which
/// row of [`hand_rows`] is lit. Row 0 waits for Start; `again`: the last
/// try ended without DFU mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hand {
    pub row: usize,
    pub again: bool,
}

/// How long the last row ("Let go when this changes") waits for DFU mode
/// before the try counts as failed.
pub const LATE: Duration = Duration::from_secs(6);

/// The rows of a run with the buttons alone, each with the time it is lit
/// for (zero: none of its own): Start and a moment to get ready, as the
/// guided way has them, then [`by_hand_rows`], each for as long as it says
/// (at least 3 s) but the last, which waits for DFU mode. The power cord's
/// steps have nothing to start: they are the list as it is, without times.
pub fn hand_rows(sequence: Sequence) -> Vec<(Vec<Part>, Duration)> {
    let steps = by_hand_rows(sequence);
    if sequence == Sequence::Cable {
        return steps.into_iter().map(|(parts, _)| (parts, Duration::ZERO)).collect();
    }
    let last = steps.len() - 1;
    // "~10 s": the seconds a row names.
    let seconds = |time: Option<&str>| time.map_or(0, |t| t.chars().filter(char::is_ascii_digit).collect::<String>().parse::<u64>().unwrap_or(0));
    let start = [(vec![Part::Start], Duration::ZERO), (vec![Part::Text("Get ready")], GET_READY)];
    let steps = steps.into_iter().enumerate().map(|(i, (parts, time))| (parts, if i < last { Duration::from_secs(seconds(time).max(3)) } else { Duration::ZERO }));
    start.into_iter().chain(steps).collect()
}

/// The names of a by-hand run's timers, one per row, so that each row's
/// timer starts anew.
const HAND_TIMERS: [&str; 8] = ["hand-1", "hand-2", "hand-3", "hand-4", "hand-5", "hand-6", "hand-7", "hand-8"];

impl Hand {
    /// Whether the run counts down (Start was pressed).
    pub fn running(&self) -> bool {
        self.row > 0
    }

    /// The lit row's timer: its name and how long it runs. The last row's
    /// is how long DFU mode may still take ([`LATE`]).
    pub fn timer(&self, sequence: Sequence) -> Option<(&'static str, Duration)> {
        if !self.running() {
            return None;
        }
        let rows = hand_rows(sequence);
        let (_, time) = rows.get(self.row)?;
        let name = HAND_TIMERS.get(self.row - 1)?;
        Some((name, if self.row + 1 == rows.len() { LATE } else { *time }))
    }

    /// The run after the lit row's time is over: the next row, or (the last
    /// one waited in vain) back at Start, a try that didn't work.
    pub fn next(&self, sequence: Sequence) -> Hand {
        match self.row + 1 < hand_rows(sequence).len() {
            true => Hand { row: self.row + 1, again: false },
            false => Hand { row: 0, again: true },
        }
    }

    /// The lit row's countdown `seconds` into it: how many seconds are left
    /// and how far it is (0 to 1). None for a row without a time of its own
    /// (Start, and the last, which waits).
    pub fn countdown(&self, sequence: Sequence, seconds: f32) -> Option<(f32, f32)> {
        let rows = hand_rows(sequence);
        let (_, time) = rows.get(self.row).filter(|_| self.running() && self.row + 1 < rows.len())?;
        let total = time.as_secs_f32();
        Some(((total - seconds).max(0.), (seconds / total).clamp(0., 1.)))
    }
}

/// The power cord steps (5.22): where tvOS can't be reached, the cable
/// stays connected and the power cord goes out and back in.
pub fn power_cord_rows() -> Vec<(Vec<Part>, Option<&'static str>)> {
    use Part::*;
    vec![
        (vec![Text("Unplug the "), Button("power cord")], None),
        (vec![Text("Plug the "), Button("power cord"), Text(" back in")], None),
        (vec![Text("Wait until this window changes")], None),
    ]
}

/// 5.23: the steps into a boot ROM's download mode for a device that is
/// opened for it (the Fire TV Stick: its CLK test point held to ground
/// while it starts). A static list: nothing to start, the window waits.
pub fn download_rows(model: crate::Model) -> Vec<(Vec<Part>, Option<&'static str>)> {
    use Part::*;
    match model {
        crate::Model::FireTvStick => vec![
            (vec![Text("Unplug the stick and open its case")], None),
            (vec![Text("Connect the "), Button("CLK"), Text(" and "), Button("GND"), Text(" points with tweezers")], None),
            (vec![Text("Keep them connected while plugging the stick back in")], None),
            (vec![Text("Let go when this window changes")], None),
        ],
        _ => Vec::new(),
    }
}

/// Into Samsung's download mode, where a Galaxy without lk2nd gets it: the
/// phone off and connected, three buttons held as it starts, then Volume Up
/// on the warning it shows.
pub fn download_mode_rows() -> Vec<(Vec<Part>, Option<&'static str>)> {
    use Part::*;
    vec![
        (vec![Text("Connect your iPad to this computer and turn it off")], None),
        (vec![Text("Hold "), Button("Volume Down"), Text(", "), Button("Home"), Text(" and "), Button("Power"), Text(" together")], Some("~5 s")),
        (vec![Text("Let go when the warning shows, then press "), Button("Volume Up")], None),
        (vec![Text("Wait until this window changes")], None),
    ]
}

/// The lit step's countdown, `seconds` into the phase: how many seconds are
/// left and how far it is (0 to 1). The Buttons' step 3 runs through two
/// phases (the restart goes out in its middle). The cable's step counts
/// nothing down.
pub fn countdown(run: &Run, seconds: f32) -> Option<(f32, f32)> {
    let s = |d: Duration| d.as_secs_f32();
    let (done, total) = match (&run.phase, run.way()) {
        (_, Way::Cable) => return None,
        (Phase::GetReady, _) => (seconds, s(GET_READY)),
        (Phase::Hold, Way::Remote) => (seconds, s(HOLD)),
        (Phase::LetGo, Way::Remote) => (seconds, s(KEEP_HOLDING)),
        (Phase::Hold, _) => (seconds, s(HOLD + RESTARTED)),
        (Phase::Restarted, _) => (s(HOLD) + seconds, s(HOLD + RESTARTED)),
        (Phase::LetGo, _) => (seconds, s(LET_GO)),
        (Phase::Ready { .. } | Phase::Waiting, _) => return None,
    };
    Some(((total - done).max(0.), (done / total).clamp(0., 1.)))
}

/// How lit each of the run's two buttons is now (held, power): both while
/// held, the one still held while letting go; the remote's both throughout.
pub fn held(run: &Run) -> (f32, f32) {
    match (&run.phase, run.way()) {
        (Phase::Ready { .. } | Phase::GetReady | Phase::Waiting, _) => (0., 0.),
        (_, Way::Cable) => (1., 0.),
        (Phase::Hold | Phase::Restarted, _) => (1., 1.),
        (Phase::LetGo, Way::Remote) => (1., 1.),
        (Phase::LetGo, _) => (1., 0.),
    }
}

/// What became of the run after an event. USB events also reach the
/// state, which keeps its record of what is on USB whatever the run does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The run goes on in this phase.
    Run(Phase, Vec<Effect>),
    /// The run is over without DFU mode: the device is not in recovery any
    /// more (unplugged, back in its system, or gone too long). The state forgets it.
    Over,
    /// Not the run's business: the state handles the event as without a run.
    Pass,
}

/// The run of `device`, now in `phase`, given `event`. DFU mode and the
/// device showing up in another mode than recovery are the state's to
/// handle (Pass, or Over where it started its system); so is any event
/// about another device.
pub fn next(phase: Phase, device: &Device, event: &Event) -> Next {
    let id = &device.id;
    let none = Vec::new;
    let way = way(device.sequence);
    match (phase, event) {
        // The cable's run: no countdown to get ready, nobody to stop it.
        (Phase::Ready { .. }, Event::Continue) if way == Way::Cable => Next::Run(Phase::Hold, vec![Effect::PrepareRecovery(id.clone())]),
        (Phase::Ready { .. }, Event::Continue) => Next::Run(Phase::GetReady, vec![Effect::PrepareRecovery(id.clone())]),
        (Phase::Hold, Event::Cancel) if way == Way::Cable => Next::Run(Phase::Hold, none()),
        // The remote's buttons stay held after the restart (step 4).
        (Phase::Hold, Event::Timeout) if way == Way::Remote => Next::Run(Phase::LetGo, vec![Effect::RestartFromRecovery(id.clone())]),
        // The cable's: the restart, then the wait for DFU mode.
        (Phase::Restarted, Event::Timeout) if way == Way::Cable => Next::Run(Phase::Waiting, none()),
        // Stop, before the restart went out.
        (Phase::GetReady | Phase::Hold, Event::Cancel) => Next::Run(Phase::ready(), none()),
        (Phase::GetReady, Event::Timeout) => Next::Run(Phase::Hold, none()),
        (Phase::Hold, Event::Timeout) => Next::Run(Phase::Restarted, vec![Effect::RestartFromRecovery(id.clone())]),
        (Phase::Restarted, Event::Timeout) => Next::Run(Phase::LetGo, none()),
        // No DFU mode while Home was held: let go, and wait for the device.
        (Phase::LetGo, Event::Timeout) => Next::Run(Phase::Waiting, none()),
        // Nothing showed for long: whatever comes now is not the run's.
        (Phase::Waiting, Event::Timeout) => Next::Over,
        // The installer couldn't talk to it: the steps again, with why.
        (Phase::GetReady | Phase::Hold | Phase::Restarted, Event::RecoveryFailed(why)) => {
            Next::Run(Phase::Ready { again: false, problem: Some(why.clone()) }, none())
        }
        // Unplugged before the restart: the run is over. Off USB after it is
        // expected (the state notes it as for any detach; the run stays).
        (phase, Event::Detached { id: gone }) if gone == id && !phase.restarting() => Next::Over,
        // Back in recovery after the restart: that attempt didn't work.
        (phase, Event::Attached { device: d, mode: UsbMode::Recovery }) if &d.id == id && phase.restarting() => {
            Next::Run(Phase::Ready { again: true, problem: None }, none())
        }
        // Started its system instead: that attempt is over at once, and the
        // way into recovery mode is offered again without waiting further.
        (phase, Event::Attached { device: d, mode: UsbMode::Normal }) if &d.id == id && phase.restarting() => Next::Over,
        // Everything else, DFU mode and other modes included, is the state's.
        _ => Next::Pass,
    }
}

#[cfg(test)]
mod download_mode_tests {
    use super::*;

    #[test]
    fn download_mode_holds_three_buttons_then_confirms_with_volume_up() {
        let rows = download_mode_rows();
        let buttons: Vec<&str> = rows
            .iter()
            .flat_map(|(parts, _)| parts)
            .filter_map(|p| match p {
                Part::Button(b) => Some(*b),
                _ => None,
            })
            .collect();
        assert_eq!(buttons, ["Volume Down", "Home", "Power", "Volume Up"]);
        assert_eq!(
            crate::words_for(6, "Connect your iPad to this computer and turn it off"),
            "Connect your Galaxy to this computer and turn it off"
        );
    }
}
