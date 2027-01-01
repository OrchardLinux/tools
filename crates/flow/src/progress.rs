//! How far a split's shrink has got (installer-app.pen 8.11b, T.4b, I2.1b),
//! from resize-apfs's operation record: the container's size before, its
//! latest measured size, the target and the running step's target. The
//! measured size changes only after a step APFS confirmed, so what shows as
//! released is done; the running step is the lighter part of the bar.

/// The shrink's progress, as the engine last reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitProgress {
    /// The APFS container's size before the split (plan.before).
    pub before_bytes: u64,
    /// The size it shrinks to (plan.targetBytes).
    pub target_bytes: u64,
    /// Its latest measured size (observedCapacityBytes).
    pub measured_bytes: u64,
    /// The running step's target (apfsStep.targetBytes), while one runs.
    pub step_target_bytes: Option<u64>,
    /// The size the running step started from (apfsStep.fromBytes): what
    /// the step moves is the difference. The ramdisk route's one step is
    /// the whole shrink, from plan.before.
    pub step_from_bytes: Option<u64>,
    /// When the engine last confirmed the operation (lastConfirmedAt) and
    /// when it started (startedAt), in Unix seconds on this computer's
    /// clock: the device's own times, taken relative to the snapshot's.
    pub confirmed_at: Option<u64>,
    pub started_at: Option<u64>,
    /// When the current step started (stepStartedAt), on the same clock.
    pub step_started_at: Option<u64>,
}

/// How long one APFS shrink step may run before it counts as stuck: 45
/// minutes. No step the engine starts comes near it. resize-apfs sizes each
/// step to take about 40 s (`ShrinkSteps.targetCallSeconds`) and halves the
/// next after one past 60 s. The largest step it can start moves 16 GiB
/// (`maximumFallbackStepBytes`, a step without a space map; with one, at
/// most 8 GiB, `maximumBudget`), and the slowest storage its code names
/// moves 256 MiB in about 25 s (`firstBudget`), so 100 s per GiB: even a
/// 16 GiB step there ends within 27 minutes. A step still running at 45
/// minutes is stuck, not slow. A larger step (the ramdisk route shrinks
/// the whole container in one APFSContainerResize call) gets the same time
/// per byte: see [`SplitProgress::stuck_after`].
pub const STEP_STUCK_SECONDS: u64 = 45 * 60;

/// The largest step [`STEP_STUCK_SECONDS`] was measured against: 16 GiB,
/// resize-apfs's `maximumFallbackStepBytes`.
pub const LARGEST_STEP_BYTES: u64 = 16 << 30;

impl SplitProgress {
    /// What the whole shrink releases.
    pub fn total_bytes(&self) -> u64 {
        self.before_bytes.saturating_sub(self.target_bytes)
    }

    /// What the confirmed steps released so far.
    pub fn released_bytes(&self) -> u64 {
        self.before_bytes.saturating_sub(self.measured_bytes).min(self.total_bytes())
    }

    /// What the running step releases once APFS confirms it.
    pub fn running_bytes(&self) -> u64 {
        let floor = self.step_target_bytes.unwrap_or(self.measured_bytes).max(self.target_bytes);
        self.measured_bytes.saturating_sub(floor).min(self.total_bytes() - self.released_bytes())
    }

    /// Whole percent released, rounded down: 100 only once all of it is.
    pub fn percent(&self) -> u32 {
        match self.total_bytes() {
            0 => 0,
            total => (u128::from(self.released_bytes()) * 100 / u128::from(total)) as u32,
        }
    }

    /// The parts of the bar: released, and the running step after it (0 to 1).
    pub fn fractions(&self) -> (f32, f32) {
        match self.total_bytes() {
            0 => (0., 0.),
            total => (self.released_bytes() as f32 / total as f32, self.running_bytes() as f32 / total as f32),
        }
    }

    /// "12.4 of 32 GB released".
    pub fn released_text(&self) -> String {
        format!("{} of {} GB released", gb_text(self.released_bytes()), gb_text(self.total_bytes()))
    }

    /// Seconds since the engine last confirmed it, at NOW (Unix seconds).
    pub fn confirmed_ago(&self, now: u64) -> Option<u64> {
        self.confirmed_at.map(|t| now.saturating_sub(t))
    }

    /// Seconds since it started, at NOW (Unix seconds).
    pub fn running_for(&self, now: u64) -> Option<u64> {
        self.started_at.map(|t| now.saturating_sub(t))
    }

    /// Seconds the running shrink step has run, at NOW (Unix seconds):
    /// only while one runs, a step whose target the measured size hasn't
    /// reached yet. Between steps, and before the first, None.
    pub fn step_running_for(&self, now: u64) -> Option<u64> {
        let target = self.step_target_bytes?;
        (target < self.measured_bytes).then_some(())?;
        self.step_started_at.map(|t| now.saturating_sub(t))
    }

    /// Seconds the running step may run before it counts as stuck:
    /// [`STEP_STUCK_SECONDS`] for a step of up to [`LARGEST_STEP_BYTES`],
    /// and as long again for every further 16 GiB it moves (about 169 s per
    /// GiB, against the 100 s per GiB of the slowest storage resize-apfs
    /// names: the same margin). A step whose size isn't known gets 45 min.
    pub fn stuck_after(&self) -> u64 {
        let moved = match (self.step_from_bytes, self.step_target_bytes) {
            (Some(from), Some(target)) => from.saturating_sub(target),
            _ => 0,
        };
        let scaled = u128::from(moved) * u128::from(STEP_STUCK_SECONDS) / u128::from(LARGEST_STEP_BYTES);
        STEP_STUCK_SECONDS.max(u64::try_from(scaled).unwrap_or(u64::MAX))
    }

    /// The step has run past [`SplitProgress::stuck_after`] at NOW: why the
    /// split is given up ("A shrink step has run for 47 min without finishing.").
    pub fn stuck(&self, now: u64) -> Option<String> {
        let ran = self.step_running_for(now).filter(|&s| s >= self.stuck_after())?;
        Some(format!("A shrink step has run for {} without finishing.", minutes_text(ran)))
    }
}

/// Bytes as GB (10^9) with one decimal, without a trailing ".0": "12.4", "32".
pub fn gb_text(bytes: u64) -> String {
    let tenths = (bytes + 50_000_000) / 100_000_000;
    match tenths % 10 {
        0 => format!("{}", tenths / 10),
        d => format!("{}.{d}", tenths / 10),
    }
}

/// "12 min", "1 h 14 min": how long something has run.
pub fn minutes_text(seconds: u64) -> String {
    let minutes = seconds / 60;
    match minutes / 60 {
        0 => format!("{minutes} min"),
        h => format!("{h} h {} min", minutes % 60),
    }
}

/// "4 s", or "3 min" from two minutes on: how long ago it was confirmed.
pub fn ago_text(seconds: u64) -> String {
    if seconds < 120 {
        format!("{seconds} s")
    } else {
        format!("{} min", seconds / 60)
    }
}

/// The splitting screen's status line: "still working · confirmed 4 s ago ·
/// current step 35 s · 12 min so far". Without the engine's times, `window_seconds` (how long
/// the window has watched the split) stands in for how long it has run.
pub fn liveness_text(progress: Option<&SplitProgress>, now: u64, window_seconds: u64) -> String {
    let mut parts = vec!["still working".to_owned()];
    if let Some(ago) = progress.and_then(|p| p.confirmed_ago(now)) {
        parts.push(format!("confirmed {} ago", ago_text(ago)));
    }
    if let Some(step) = progress.and_then(|p| p.step_running_for(now)) {
        parts.push(format!("current step {}", ago_text(step)));
    }
    let ran = progress.and_then(|p| p.running_for(now)).unwrap_or(window_seconds);
    parts.push(format!("{} so far", minutes_text(ran)));
    parts.join(" · ")
}

/// This computer's clock in Unix seconds.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    /// 8.11b: a 128 GB iPad shrinking to 96 GB, 12.4 GB released, a step
    /// of about 2.1 GB running.
    fn ipad() -> SplitProgress {
        SplitProgress {
            before_bytes: 128 * GB,
            target_bytes: 96 * GB,
            measured_bytes: 128 * GB - 12_400_000_000,
            step_target_bytes: Some(128 * GB - 14_500_000_000),
            step_from_bytes: None,
            confirmed_at: Some(1_000_000),
            started_at: Some(1_000_000 - 12 * 60),
            step_started_at: Some(1_000_000 - 31),
        }
    }

    #[test]
    fn released_is_before_minus_measured_of_before_minus_target() {
        let p = ipad();
        assert_eq!(p.total_bytes(), 32 * GB);
        assert_eq!(p.released_bytes(), 12_400_000_000);
        assert_eq!(p.released_text(), "12.4 of 32 GB released");
        assert_eq!(p.percent(), 38);
        assert_eq!(p.running_bytes(), 2_100_000_000);
    }

    #[test]
    fn the_percent_rounds_down_and_is_100_only_when_all_is_released() {
        // 8.11c: a 64 GB iPhone XR giving 32 GB, 27.1 released: 84.7 % shows as 84 %.
        let p = SplitProgress { before_bytes: 64 * GB, target_bytes: 32 * GB, measured_bytes: 64 * GB - 27_100_000_000, ..ipad() };
        assert_eq!(p.percent(), 84);
        let almost = SplitProgress { measured_bytes: 32 * GB + 1, ..p };
        assert_eq!(almost.percent(), 99);
        let done = SplitProgress { measured_bytes: 32 * GB, step_target_bytes: None, ..p };
        assert_eq!(done.percent(), 100);
        assert_eq!(done.released_text(), "32 of 32 GB released");
        assert_eq!(done.running_bytes(), 0);
    }

    #[test]
    fn nothing_measured_yet_is_nothing_released() {
        let p = SplitProgress { measured_bytes: 128 * GB, step_target_bytes: Some(120 * GB), ..ipad() };
        assert_eq!((p.released_bytes(), p.percent()), (0, 0));
        assert_eq!(p.released_text(), "0 of 32 GB released");
        assert_eq!(p.running_bytes(), 8 * GB);
    }

    #[test]
    fn odd_records_stay_inside_the_bar() {
        // A measurement past the target, a step aimed below it, a growth.
        let past = SplitProgress { measured_bytes: 90 * GB, step_target_bytes: Some(80 * GB), ..ipad() };
        assert_eq!((past.released_bytes(), past.running_bytes(), past.percent()), (32 * GB, 0, 100));
        let below = SplitProgress { step_target_bytes: Some(10 * GB), ..ipad() };
        assert_eq!(below.running_bytes(), below.total_bytes() - below.released_bytes());
        let (done, running) = below.fractions();
        assert!(done + running <= 1.0001);
        let grow = SplitProgress { before_bytes: 96 * GB, target_bytes: 128 * GB, measured_bytes: 100 * GB, ..ipad() };
        assert_eq!((grow.total_bytes(), grow.percent(), grow.fractions()), (0, 0, (0., 0.)));
    }

    #[test]
    fn sizes_and_times_read_as_the_design_writes_them() {
        assert_eq!(gb_text(31_600_000_000), "31.6");
        assert_eq!(gb_text(31_960_000_000), "32");
        assert_eq!(gb_text(40_000_000), "0");
        assert_eq!(minutes_text(12 * 60 + 59), "12 min");
        assert_eq!(minutes_text(74 * 60), "1 h 14 min");
        assert_eq!(ago_text(4), "4 s");
        assert_eq!(ago_text(200), "3 min");
    }

    #[test]
    fn the_status_line_takes_the_engine_times_or_the_window_timer() {
        let p = ipad();
        assert_eq!(liveness_text(Some(&p), 1_000_004, 30), "still working · confirmed 4 s ago · current step 35 s · 12 min so far");
        let long = SplitProgress { confirmed_at: Some(2_000_000 - 2), started_at: Some(2_000_000 - 74 * 60), step_started_at: Some(2_000_000 - 200), ..p };
        assert_eq!(liveness_text(Some(&long), 2_000_000, 30), "still working · confirmed 2 s ago · current step 3 min · 1 h 14 min so far");
        assert_eq!(liveness_text(None, 0, 125), "still working · 2 min so far");
        // Between two steps (the last one confirmed): no step time.
        let between = SplitProgress { step_target_bytes: Some(p.measured_bytes), ..p };
        assert_eq!(liveness_text(Some(&between), 1_000_004, 30), "still working · confirmed 4 s ago · 12 min so far");
        let unconfirmed = SplitProgress { confirmed_at: None, started_at: None, step_started_at: None, ..p };
        assert_eq!(liveness_text(Some(&unconfirmed), 1_000_000, 60), "still working · 1 min so far");
    }

    #[test]
    fn a_step_past_the_bound_is_stuck_and_only_a_running_one() {
        let p = ipad();
        let start = p.step_started_at.unwrap();
        assert_eq!(p.stuck(start + STEP_STUCK_SECONDS - 1), None);
        assert_eq!(p.stuck(start + 47 * 60).as_deref(), Some("A shrink step has run for 47 min without finishing."));
        // Confirmed (measured at its target), or no step yet, or no start time: never.
        let between = SplitProgress { step_target_bytes: Some(p.measured_bytes), ..p };
        assert_eq!(between.stuck(start + 5 * 3600), None);
        let before_first = SplitProgress { step_target_bytes: None, ..p };
        assert_eq!(before_first.stuck(start + 5 * 3600), None);
        let older = SplitProgress { step_started_at: None, ..p };
        assert_eq!(older.stuck(start + 5 * 3600), None);
    }

    #[test]
    fn the_bound_grows_with_what_the_step_moves() {
        const GIB: u64 = 1 << 30;
        let p = ipad();
        // A step of unknown size, or of up to 16 GiB (every resize-apfs
        // step): 45 min.
        assert_eq!(p.stuck_after(), STEP_STUCK_SECONDS);
        let step = |from: u64, target: u64| SplitProgress { step_from_bytes: Some(from), step_target_bytes: Some(target), measured_bytes: from, ..p };
        assert_eq!(step(120 * GIB, 104 * GIB).stuck_after(), STEP_STUCK_SECONDS);
        assert_eq!(step(120 * GIB, 118 * GIB).stuck_after(), STEP_STUCK_SECONDS);
        // The ramdisk route's one call for a whole 64 GiB shrink: 3 h, the
        // same time per byte.
        let whole = step(120 * GIB, 56 * GIB);
        assert_eq!(whole.stuck_after(), 4 * STEP_STUCK_SECONDS);
        let start = whole.step_started_at.unwrap();
        assert_eq!(whole.stuck(start + 3 * 3600 - 1), None);
        assert_eq!(whole.stuck(start + 3 * 3600).as_deref(), Some("A shrink step has run for 3 h 0 min without finishing."));
    }
}
