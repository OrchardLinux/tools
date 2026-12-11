//! A split interrupted by a restart of the iPad (installer-app.pen 8.16 to
//! 8.19b, T.15, T.15b; the state model note `g72vG`).
//!
//! The computer keeps nothing between runs: the iPad's helper keeps a copy of
//! the split's record in its shared media folder (`Media/Orchard/split.json`,
//! companion/PROTOCOL.md), which the installer reads over USB whenever it
//! finds the iPad running iPadOS. What the copy says, with what the run saw
//! of the device, decides:
//!
//! - S0 nothing to resume (no copy, or it says completed or stopped): Found.
//! - S1 interrupted: the copy says running, the iPad answers, no helper does,
//!   and it restarted: 8.16 (through DFU mode) or 8.17 (the helper app).
//! - S2 stopped for good: S1 at a step where the iPad restarted before
//!   ([`STOP_AFTER`] restarts in all): 8.19, or 8.19b where enough is free.
//! - S3 the helper back: the split continues at the approved size (8.18).
//!
//! The judgement here is pure; the runtime gathers the facts.

/// After this many restarts at the same step the installer stops trying.
pub const STOP_AFTER: u32 = 2;
/// Space already free at a stop from which the install is offered there (8.19b).
pub const INSTALL_IN_FREE_GB: u32 = 10;

/// What started the helper the copy was written by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyRoute {
    Palera1n,
    Checkra1n,
    /// The helper app (Dopamine, Amethyst).
    App,
}

impl CopyRoute {
    pub fn parse(text: &str) -> Option<CopyRoute> {
        match text {
            "palera1n" => Some(CopyRoute::Palera1n),
            "checkra1n" => Some(CopyRoute::Checkra1n),
            "app" => Some(CopyRoute::App),
            _ => None,
        }
    }
}

/// The split's copy on the iPad, in the flow's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitRecord {
    /// The record says running (a split was under way when it was written).
    pub running: bool,
    /// It says stopped by a restart that a helper started since counted
    /// (in `restarts`): the split is still to be finished.
    pub interrupted: bool,
    /// The APFS size the user approved, exactly.
    pub approved_apfs_bytes: u64,
    /// The space split between iPadOS and the system.
    pub splittable_bytes: u64,
    /// iPadOS's container as last measured.
    pub apfs_bytes: u64,
    /// The step under way: its number, the steps planned, its start and target.
    pub step: Option<(u32, u32, u64, u64)>,
    /// Restarts at this step the iPad's helper already counted. The restart
    /// that is being looked at is not among them while no helper ran since.
    pub restarts: u32,
    pub route: Option<CopyRoute>,
}

const GB: u64 = 1_000_000_000;

impl SplitRecord {
    /// What Omarchy A gets at the approved size, in whole GB (as the split screen chose it).
    pub fn omarchy_gb(&self) -> u32 {
        (self.splittable_bytes.saturating_sub(self.approved_apfs_bytes) as f64 / GB as f64).round() as u32
    }
    /// Space after iPadOS's container now, in whole GB rounded down: what the
    /// install can have without shrinking further.
    pub fn free_gb(&self) -> u32 {
        (self.splittable_bytes.saturating_sub(self.apfs_bytes) / GB) as u32
    }
    /// What iPadOS keeps now, in whole GB.
    pub fn ipados_gb(&self) -> u32 {
        (self.apfs_bytes as f64 / GB as f64).round() as u32
    }
    /// The restarts at this step, the one just seen included (a helper that
    /// started since counted it already).
    pub fn restarts_now(&self) -> u32 {
        self.restarts + u32::from(!self.interrupted)
    }
    /// S2: the iPad restarted at this step before.
    pub fn stops(&self) -> bool {
        self.restarts_now() >= STOP_AFTER
    }
    /// 8.19b: enough is free to install there.
    pub fn installs_in_free_space(&self) -> bool {
        self.free_gb() >= INSTALL_IN_FREE_GB
    }
    /// "restarted twice during APFS shrink step 34 of 196 (59 GB to 58.9 GB)".
    pub fn step_text(&self) -> Option<String> {
        let (number, planned, from, to) = self.step?;
        let times = times(self.restarts_now());
        Some(format!("restarted {times} during APFS shrink step {number} of {} ({} to {})", planned.max(number), gb(from), gb(to)))
    }
}

fn times(n: u32) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

/// 8.16 / 8.17 / T.15: what happened and what comes next (the iPad's words;
/// the screens put them for the device).
pub fn interrupted_text(record: &SplitRecord, app_helper: bool, system: &str) -> String {
    let gb = record.omarchy_gb();
    if app_helper {
        format!("Your iPad restarted while the storage was being split. Nothing was lost. Open Orchard Installer on your iPad and tap Continue. The split then continues at {gb} GB for {system}, as you approved.")
    } else {
        format!("Your iPad restarted while the storage was being split. Nothing was lost. Your iPad restarts and the installer walks you through the next steps, then the split continues at {gb} GB for {system}, as you approved.")
    }
}

/// T.15's shorter form under its warning line.
pub fn interrupted_terminal_text(record: &SplitRecord, app_helper: bool, system: &str) -> String {
    let gb = record.omarchy_gb();
    if app_helper {
        format!("Nothing was lost. Open Orchard Installer on your iPad and tap Continue. The split then continues at {gb} GB for {system}, as you approved.")
    } else {
        format!("Nothing was lost. Once the installer's app runs again, the split continues at {gb} GB for {system}, as you approved.")
    }
}

/// How 8.19 (and T.15b, I2.5) ends: where the log goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogWord {
    /// The window's "Save log".
    Save,
    /// The terminal prints where it is.
    Send,
    /// The iPad app's "Share log".
    Share,
}

/// 8.19 / 8.19b / T.15b / I2.5: why the installer stopped.
pub fn stopped_text(record: &SplitRecord, offer_free_space: bool, log: LogWord, system: &str) -> String {
    let head = format!(
        "Your iPad restarted {} at the same point while iPadOS was shrinking, so the installer stopped.",
        times(record.restarts_now())
    );
    if offer_free_space {
        return format!(
            "{head} iPadOS and your data are fine. iPadOS keeps {} GB for now, which already leaves {} GB for {system}.",
            record.ipados_gb(),
            record.free_gb()
        );
    }
    let tail = match log {
        LogWord::Save => "Save the log and send it to us: it holds your iPad's restart reports.",
        LogWord::Send => "Send us the log: it holds your iPad's restart reports.",
        LogWord::Share => "Share the log with us: it holds the restart reports.",
    };
    format!("{head} iPadOS and your data are fine, and iPadOS keeps {} GB for now. {tail}", record.ipados_gb())
}

/// "59 GB", "58.9 GB": one decimal where it isn't whole.
pub fn gb(bytes: u64) -> String {
    let tenths = (bytes as f64 / 1e8).round() as u64;
    if tenths % 10 == 0 {
        format!("{} GB", tenths / 10)
    } else {
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

/// What the installer learned from the iPad about a split (runtime to flow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitCheck {
    /// Nothing to resume: no copy, or it says completed or stopped.
    /// `helper`: a helper listens on its port.
    Clear { helper: bool },
    /// The copy couldn't be read (the iPad doesn't trust this computer, or
    /// it didn't answer): nothing is known, nothing is decided from it.
    Unknown { helper: bool },
    /// Locked since it started: nothing is read before it is unlocked once.
    Locked,
    /// A split runs and its helper is there.
    Running(SplitRecord),
    /// The iPad restarted during the split (S1, or S2 by its count).
    Interrupted(SplitRecord),
}

/// What the run saw of the device, for [`judge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// The copy, if it was read.
    pub copy: Option<SplitRecord>,
    /// The media folder was read and has no copy.
    pub absent: bool,
    /// The copy couldn't be read: the session was refused because the iPad
    /// is locked since it started.
    pub locked: bool,
    /// Something listens on the helper's port. A frozen iPad's kernel still
    /// takes the connection, so a stuck helper counts as there.
    pub helper: bool,
    /// The device dropped off USB during this run's split.
    pub detached: bool,
    /// The run saw the device attached through the whole split (it never
    /// left USB): a silent helper is then a frozen iPad, never a restart.
    pub stayed: bool,
    /// The newest panic report on the iPad is newer than the copy.
    pub panic_after_copy: bool,
}

/// Decides what the installer does with what it saw.
///
/// A restart needs evidence beyond the silent helper: the device dropped off
/// USB in this run, a panic report newer than the copy, the iPad locked since
/// it started (it ran the helper unlocked), or the run never saw the split
/// (a new run: whatever happened, the helper the copy names is gone, and the
/// iPad answers, so it isn't frozen). An iPad that never left USB while its
/// helper went silent is frozen: never into recovery mode, whatever the copy says.
pub fn judge(seen: &Seen) -> SplitCheck {
    if seen.locked {
        return SplitCheck::Locked;
    }
    let Some(copy) = seen.copy.clone() else {
        return if seen.absent { SplitCheck::Clear { helper: seen.helper } } else { SplitCheck::Unknown { helper: seen.helper } };
    };
    // Stopped by a restart a helper counted: still to be finished, by the
    // helper there or one started again.
    if copy.interrupted {
        return SplitCheck::Interrupted(copy);
    }
    if !copy.running {
        return SplitCheck::Clear { helper: seen.helper };
    }
    if seen.helper {
        return SplitCheck::Running(copy);
    }
    if seen.stayed && !seen.detached && !seen.panic_after_copy {
        // Frozen (or a hung helper on a live iPad): wait, as for any silent device.
        return SplitCheck::Unknown { helper: false };
    }
    SplitCheck::Interrupted(copy)
}

/// What the installer does once the helper answers again with a split to
/// resume: continue at exactly the approved size, or (an 8.19b choice) at
/// the size iPadOS has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    pub record: SplitRecord,
    /// Install in the space already free: split at iPadOS's size now.
    pub in_free_space: bool,
}

impl Resume {
    /// The container size the split asks for.
    pub fn apfs_bytes(&self) -> u64 {
        if self.in_free_space {
            self.record.apfs_bytes
        } else {
            self.record.approved_apfs_bytes
        }
    }
    /// What iPadOS shrinks to, in whole GB (8.18).
    pub fn ipados_gb(&self) -> u32 {
        (self.apfs_bytes() as f64 / GB as f64).round() as u32
    }
    /// Omarchy A's size, for the screens.
    pub fn omarchy_gb(&self) -> u32 {
        if self.in_free_space {
            self.record.free_gb()
        } else {
            self.record.omarchy_gb()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn record(restarts: u32) -> SplitRecord {
        SplitRecord {
            running: true,
            interrupted: false,
            approved_apfs_bytes: 96 * GB,
            splittable_bytes: 128 * GB,
            apfs_bytes: 59 * GB,
            step: Some((34, 196, 59 * GB, 58_900_000_000)),
            restarts,
            route: Some(CopyRoute::Palera1n),
        }
    }

    #[test]
    fn the_sizes_and_the_step_read_as_the_screens_say_them() {
        let r = record(1);
        assert_eq!(r.omarchy_gb(), 32);
        assert_eq!(r.ipados_gb(), 59);
        assert_eq!(r.free_gb(), 69);
        assert_eq!(r.step_text().as_deref(), Some("restarted twice during APFS shrink step 34 of 196 (59 GB to 58.9 GB)"));
        assert_eq!(record(0).step_text().as_deref(), Some("restarted once during APFS shrink step 34 of 196 (59 GB to 58.9 GB)"));
        assert!(!record(0).stops());
        assert!(record(1).stops());
        assert!(record(1).installs_in_free_space());
        let tight = SplitRecord { apfs_bytes: 120 * GB, ..record(1) };
        assert!(!tight.installs_in_free_space());
        assert_eq!(gb(52 * GB), "52 GB");
        assert_eq!(gb(51_940_000_000), "51.9 GB");
    }

    #[test]
    fn a_restart_is_told_from_a_frozen_ipad() {
        let running = Seen { copy: Some(record(0)), ..Seen::default() };
        // A new run: the iPad answers, no helper does.
        assert_eq!(judge(&running), SplitCheck::Interrupted(record(0)));
        // This run saw it leave USB and come back without its helper.
        let back = Seen { stayed: true, detached: true, ..running.clone() };
        assert_eq!(judge(&back), SplitCheck::Interrupted(record(0)));
        // It never left USB: a silent helper there is a frozen iPad.
        let frozen = Seen { stayed: true, ..running.clone() };
        assert_eq!(judge(&frozen), SplitCheck::Unknown { helper: false });
        // ... unless it left a panic report newer than the copy.
        assert_eq!(judge(&Seen { panic_after_copy: true, ..frozen }), SplitCheck::Interrupted(record(0)));
        // The helper still listens: it is still splitting (or stuck in its call).
        let alive = Seen { helper: true, detached: true, ..running.clone() };
        assert_eq!(judge(&alive), SplitCheck::Running(record(0)));
        // Locked since it started: nothing is decided before the unlock.
        assert_eq!(judge(&Seen { locked: true, ..running.clone() }), SplitCheck::Locked);
        // Nothing read: nothing decided.
        assert_eq!(judge(&Seen { helper: true, ..Seen::default() }), SplitCheck::Unknown { helper: true });
        // Read, and no copy there: nothing to resume.
        assert_eq!(judge(&Seen { absent: true, ..Seen::default() }), SplitCheck::Clear { helper: false });
        // A finished or stopped split leaves nothing to resume.
        let done = Seen { copy: Some(SplitRecord { running: false, ..record(0) }), ..Seen::default() };
        assert_eq!(judge(&done), SplitCheck::Clear { helper: false });
        // Stopped by a restart a helper counted since: to be finished, helper there or not.
        let counted = SplitRecord { running: false, interrupted: true, ..record(1) };
        assert_eq!(judge(&Seen { copy: Some(counted.clone()), helper: true, ..Seen::default() }), SplitCheck::Interrupted(counted.clone()));
        assert_eq!(counted.restarts_now(), 1);
        assert!(!counted.stops());
    }

    #[test]
    fn the_words_are_the_designs() {
        assert_eq!(
            stopped_text(&record(1), false, LogWord::Save, "Omarchy A"),
            "Your iPad restarted twice at the same point while iPadOS was shrinking, so the installer stopped. iPadOS and your data are fine, and iPadOS keeps 59 GB for now. Save the log and send it to us: it holds your iPad's restart reports."
        );
        let freed = SplitRecord { apfs_bytes: 52 * GB, splittable_bytes: 64 * GB, ..record(1) };
        assert_eq!(
            stopped_text(&freed, true, LogWord::Save, "Omarchy A"),
            "Your iPad restarted twice at the same point while iPadOS was shrinking, so the installer stopped. iPadOS and your data are fine. iPadOS keeps 52 GB for now, which already leaves 12 GB for Omarchy A."
        );
        assert_eq!(
            interrupted_text(&record(0), false, "Omarchy A"),
            "Your iPad restarted while the storage was being split. Nothing was lost. Your iPad restarts and the installer walks you through the next steps, then the split continues at 32 GB for Omarchy A, as you approved."
        );
    }

    #[test]
    fn a_resume_asks_for_the_approved_size_or_the_size_now() {
        let r = Resume { record: record(1), in_free_space: false };
        assert_eq!((r.apfs_bytes(), r.omarchy_gb()), (96 * GB, 32));
        let here = Resume { in_free_space: true, ..r };
        assert_eq!((here.apfs_bytes(), here.omarchy_gb()), (59 * GB, 69));
    }
}
