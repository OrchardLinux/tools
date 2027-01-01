//! The installer's state: one stage at a time, changed only by `handle`, with
//! no I/O. What the device and the work report comes in as events; what has
//! to happen goes out as effects, which the engine carries out.
//!
//! The stages follow the screens. Everything else the screens show is read
//! from the last storage report, the release and the downloads, never kept
//! twice.
use orchard_boards::install_plan::{root_floor, BOOT_BYTES};
use serde::Serialize;

const GB: u64 = 1_000_000_000;
const MIB: u64 = 1 << 20;
/// Room iOS keeps beyond what it uses, where the divider starts (the
/// tethered installer's rule).
const SUGGESTED_BUFFER: u64 = 10 * GB;
/// Free space iOS keeps on top of what a shrink leaves it and what is still
/// to be downloaded.
const HEADROOM: u64 = GB;
/// A split the engine has not confirmed for this long is shown as reconnecting.
const QUIET_SECONDS: f64 = 15.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub name: String,
    /// `iPhone`, `iPad` or `iPod touch`.
    pub kind: String,
    /// `iOS` or `iPadOS`.
    pub os: String,
}

/// A partition after iOS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outside {
    #[serde(skip)]
    pub id: String,
    pub name: String,
    pub filesystem: String,
    pub bytes: u64,
}

/// The storage as last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storage {
    /// Names this exact layout; a split is asked for against it.
    pub revision: String,
    pub sector: u64,
    /// iOS's partition.
    pub ios_bytes: u64,
    pub ios_used_bytes: u64,
    /// The least iOS says it can shrink to.
    pub ios_min_bytes: Option<u64>,
    /// All the space after iOS, free space included.
    pub outside_bytes: u64,
    pub outside: Vec<Outside>,
    /// Why this layout cannot be installed to, when it can't.
    pub issue: Option<String>,
}

impl Storage {
    pub fn total_bytes(&self) -> u64 {
        self.ios_bytes + self.outside_bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationStatus {
    Running,
    Completed,
    Stopped,
}

/// Which of the three lines of the splitting screen the engine is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SplitStep {
    Check,
    Resize,
    Verify,
}

/// The engine's split, as last reported.
#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    pub id: String,
    pub status: OperationStatus,
    pub message: Option<String>,
    pub target_ios_bytes: u64,
    pub step: SplitStep,
    /// Seconds since it started and since the engine last confirmed it.
    pub elapsed_seconds: f64,
    pub confirmed_seconds_ago: Option<f64>,
    /// How far a running shrink has got (I2.1b), once the engine measured.
    pub progress: Option<orchard_flow::SplitProgress>,
}

/// What is installed, known once the release and the board data are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub system: String,
    pub device_name: String,
    /// Whether this device can be installed to.
    pub supported: bool,
    pub user: String,
    /// The least space the system needs after iOS.
    pub needed_bytes: u64,
    /// The space the release recommends for the system in all
    /// (`recommended_bytes`), where it says; below it the split goes on, and
    /// the screens ask first (`below_recommended` in the split's view).
    pub recommended_bytes: Option<u64>,
    /// What the downloads still take on iOS's side.
    pub download_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Downloads {
    Downloading,
    Ready,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub password: String,
    pub pin: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// What the app opens with. The user goes on once the storage, the
    /// release and the board are known.
    Welcome,
    Unsupported,
    Split { refused: Option<String> },
    /// `operation` is the engine's id for the split, once it has started.
    Splitting { target_ios_bytes: u64, operation: Option<String> },
    SplitDone,
    Account,
    Writing { percent: u8 },
    Finishing,
    Installed { seconds: f64 },
    Failed { message: String, detail: String },
    /// I2.5: the iPad restarted at the same step of the shrink again; the
    /// installer stopped (installer-app.pen note g72vG).
    SplitStopped { record: orchard_flow::SplitRecord },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The helper's copy of the split's record (Media/Orchard/split.json),
    /// sent before each storage report.
    Record(Option<orchard_flow::SplitRecord>),
    Target(Target),
    Storage { storage: Storage, operation: Option<Operation> },
    /// The engine took the split and named it.
    SplitStarted(String),
    SplitRefused(String),
    Downloads(Downloads),
    /// A download or the firmware build failed in a way waiting won't mend.
    DownloadFailed(String),
    /// Bytes still to download changed.
    Remaining(u64),
    Progress(u8),
    FinishingUp,
    Installed { seconds: f64 },
    InstallFailed { message: String, detail: String },
    // What the user does.
    Split { ios_bytes: u64 },
    Keep,
    Check,
    Continue,
    Install(Account),
    Retry,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Have the engine resize iOS and erase the partitions after it.
    Split { ios_bytes: u64, revision: String, replacing: Vec<String> },
    /// Have the engine read the storage again now.
    Refresh,
    /// Downloads run, or wait (while iOS is resized).
    Downloads(bool),
    Install(Account),
}

/// A request the stage or the storage does not allow; nothing changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

fn refused<T>(message: &str) -> Result<T, Refused> {
    Err(Refused(message.into()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Flow {
    pub stage: Stage,
    pub device: Device,
    pub target: Option<Target>,
    pub storage: Option<Storage>,
    pub operation: Option<Operation>,
    pub downloads: Downloads,
    /// The system's name until the release says it (the installer's stamp).
    pub system: Option<String>,
    /// Why the downloads cannot finish, until the user tries again.
    pub broken: Option<String>,
    /// The split's copy as the helper last reported it.
    pub record: Option<orchard_flow::SplitRecord>,
    /// The split under way continues one a restart interrupted (I2.4).
    pub continuing: bool,
}

impl Flow {
    pub fn new(device: Device) -> Flow {
        Flow { stage: Stage::Welcome, device, target: None, storage: None, operation: None, downloads: Downloads::Downloading, system: None, broken: None, record: None, continuing: false }
    }

    /// The limits of a split, from the storage and the release.
    fn limits(&self) -> Option<Limits> {
        let (storage, target) = (self.storage.as_ref()?, self.target.as_ref()?);
        let total = storage.total_bytes();
        let needed = target.needed_bytes;
        // iOS's own minimum, plus what is still to arrive on its side.
        let min = storage.ios_min_bytes.map(|m| align_up(m + target.download_bytes + HEADROOM, storage.sector));
        let max = align_down(total.saturating_sub(needed), storage.sector);
        let fits = storage.outside_bytes >= needed;
        let floor = min.unwrap_or(storage.ios_used_bytes);
        let suggested = if fits {
            storage.ios_bytes
        } else {
            let system = (total / 2).min(total.saturating_sub(storage.ios_used_bytes + SUGGESTED_BUFFER)).max(needed);
            // Whole gigabytes, as the divider moves.
            (total.saturating_sub(system) / GB * GB).clamp(floor.min(max), max)
        };
        let recommended = target.recommended_bytes.unwrap_or(0).max(needed);
        Some(Limits { min, max, suggested, needed, recommended, fits })
    }

    pub fn handle(&mut self, event: Event) -> Result<Vec<Effect>, Refused> {
        let mut effects = Vec::new();
        match event {
            Event::Target(target) => {
                let supported = target.supported;
                self.target = Some(target);
                if self.stage == Stage::Welcome {
                    if !supported {
                        self.stage = Stage::Unsupported;
                    } else if !self.split_runs() {
                        // As early as it can be known that they are wanted.
                        effects.push(Effect::Downloads(true));
                    }
                }
            }
            Event::Record(record) => self.record = record,
            Event::Storage { storage, operation } => {
                self.storage = Some(storage);
                self.operation = operation;
                // The app opened again after the iPad restarted during the split
                // (the helper counted the restart): on at the approved size
                // without asking (I2.4), or stopped after the second restart at
                // the same step (I2.5).
                let interrupted = self.record.clone().filter(|r| r.interrupted);
                if let (Stage::Welcome, Some(record)) = (&self.stage, interrupted) {
                    let idle = self.operation.as_ref().is_none_or(|op| op.status != OperationStatus::Running);
                    if idle && record.stops() {
                        self.stage = Stage::SplitStopped { record };
                    } else if idle {
                        let storage = self.storage.as_ref().expect("just set");
                        if storage.issue.is_none() && storage.total_bytes() == record.splittable_bytes {
                            let ios_bytes = record.approved_apfs_bytes;
                            effects.push(Effect::Downloads(false));
                            effects.push(Effect::Split {
                                ios_bytes,
                                revision: storage.revision.clone(),
                                replacing: storage.outside.iter().map(|p| p.id.clone()).collect(),
                            });
                            self.continuing = true;
                            self.stage = Stage::Splitting { target_ios_bytes: ios_bytes, operation: None };
                        }
                    }
                }
                // A split that was running before this helper started is
                // followed at once, whatever the app was showing.
                if let (Stage::Welcome, Some(op)) = (&self.stage, &self.operation) {
                    if op.status == OperationStatus::Running {
                        self.stage = Stage::Splitting { target_ios_bytes: op.target_ios_bytes, operation: Some(op.id.clone()) };
                        effects.push(Effect::Downloads(false));
                    }
                }
                self.follow_split(&mut effects);
            }
            Event::SplitStarted(id) => {
                if let Stage::Splitting { operation, .. } = &mut self.stage {
                    *operation = Some(id);
                }
            }
            Event::SplitRefused(why) => {
                if matches!(self.stage, Stage::Splitting { .. }) {
                    self.stage = Stage::Split { refused: Some(why) };
                    effects.push(Effect::Downloads(true));
                }
            }
            Event::Downloads(state) => self.downloads = state,
            Event::DownloadFailed(detail) => self.broken = Some(detail),
            Event::Remaining(bytes) => {
                if let Some(target) = &mut self.target {
                    target.download_bytes = bytes;
                }
            }
            Event::Progress(percent) => {
                if matches!(self.stage, Stage::Writing { .. }) {
                    self.stage = Stage::Writing { percent: percent.min(100) };
                }
            }
            Event::FinishingUp => {
                if matches!(self.stage, Stage::Writing { .. }) {
                    self.stage = Stage::Finishing;
                }
            }
            Event::Installed { seconds } => {
                if matches!(self.stage, Stage::Writing { .. } | Stage::Finishing) {
                    self.stage = Stage::Installed { seconds };
                }
            }
            Event::InstallFailed { message, detail } => {
                if matches!(self.stage, Stage::Writing { .. } | Stage::Finishing) {
                    self.stage = Stage::Failed { message, detail };
                }
            }
            Event::Split { ios_bytes } => {
                let (Stage::Split { .. }, Some(storage), Some(limits)) = (&self.stage, &self.storage, self.limits()) else {
                    return refused("The storage can't be split now.");
                };
                let ios_bytes = align_down(ios_bytes, storage.sector);
                if ios_bytes > limits.max || limits.min.is_some_and(|min| ios_bytes < min) {
                    return refused("That size is outside what the storage allows.");
                }
                // Between the system's minimum and its recommendation the split
                // goes on: never refused there.
                // TODO(space-confirm): once Henrik approves its design, the app
                // asks first ("less than the recommended …, install anyway?")
                // where ios_bytes > recommended_max_ios_bytes of the split's view.
                effects.push(Effect::Downloads(false));
                effects.push(Effect::Split {
                    ios_bytes,
                    revision: storage.revision.clone(),
                    replacing: storage.outside.iter().map(|p| p.id.clone()).collect(),
                });
                self.stage = Stage::Splitting { target_ios_bytes: ios_bytes, operation: None };
            }
            Event::Keep => {
                if !matches!(self.stage, Stage::Split { .. }) || !self.limits().is_some_and(|l| l.fits) {
                    return refused("The storage has no room for the system yet.");
                }
                self.stage = Stage::Account;
            }
            Event::Check => {
                if !matches!(self.stage, Stage::Split { .. }) {
                    return refused("The storage can't be checked now.");
                }
                self.stage = Stage::Split { refused: None };
                effects.push(Effect::Refresh);
            }
            Event::Continue => match self.stage {
                Stage::Welcome => {
                    let (Some(_), Some(storage)) = (&self.target, &self.storage) else {
                        return refused("The storage is still being checked.");
                    };
                    self.stage = match &storage.issue {
                        Some(issue) => Stage::Failed { message: "The storage isn't laid out the way the installer knows.".into(), detail: issue.clone() },
                        None => Stage::Split { refused: None },
                    };
                }
                Stage::SplitDone => self.stage = Stage::Account,
                _ => return refused("There is nothing to continue from."),
            },
            Event::Install(account) => {
                if self.stage != Stage::Account {
                    return refused("The install can't start now.");
                }
                if self.downloads != Downloads::Ready {
                    return refused("The download hasn't finished yet.");
                }
                if account.password.chars().count() < 8 || account.password.contains(['\n', '\0']) {
                    return refused("The password needs 8 characters or more.");
                }
                if account.pin.len() != 6 || !account.pin.bytes().all(|b| b.is_ascii_digit()) {
                    return refused("The PIN needs exactly 6 digits.");
                }
                self.stage = Stage::Writing { percent: 0 };
                effects.push(Effect::Install(account));
            }
            Event::Retry => {
                if !matches!(self.stage, Stage::Failed { .. }) {
                    return refused("There is nothing to try again.");
                }
                // The storage decides anew: a failed install may have left
                // partitions, which the next one erases.
                self.broken = None;
                self.stage = if self.limits().is_some_and(|l| l.fits) { Stage::Account } else { Stage::Split { refused: None } };
                effects.push(Effect::Downloads(true));
            }
        }
        if !matches!(self.stage, Stage::Splitting { .. }) {
            self.continuing = false;
        }
        // Without its downloads the install cannot start: said where the
        // user would wait for them.
        if let (Stage::Account, Some(detail)) = (&self.stage, &self.broken) {
            let message = format!("Something went wrong while downloading it. {} and your data weren't touched.", self.device.os);
            self.stage = Stage::Failed { message, detail: detail.clone() };
        }
        Ok(effects)
    }

    fn split_runs(&self) -> bool {
        self.operation.as_ref().is_some_and(|op| op.status == OperationStatus::Running)
    }

    /// Whether everything the split screen needs is known.
    fn checked(&self) -> bool {
        self.target.is_some() && self.storage.is_some()
    }

    /// The split's end, as the engine reports it for the operation it named.
    fn follow_split(&mut self, effects: &mut Vec<Effect>) {
        let (Stage::Splitting { operation: Some(id), .. }, Some(op)) = (&self.stage, &self.operation) else { return };
        if &op.id != id {
            return;
        }
        match op.status {
            OperationStatus::Running => {}
            OperationStatus::Completed => {
                self.stage = Stage::SplitDone;
                effects.push(Effect::Downloads(true));
            }
            OperationStatus::Stopped => {
                self.stage = Stage::Split { refused: Some(op.message.clone().unwrap_or_else(|| "The split stopped.".into())) };
                effects.push(Effect::Downloads(true));
            }
        }
    }

    /// What the app shows (PROTOCOL.md).
    pub fn view(&self) -> serde_json::Value {
        use serde_json::{json, Value};
        let screen = match &self.stage {
            Stage::Welcome => "welcome",
            Stage::Unsupported => "unsupported",
            Stage::Split { .. } => "split",
            Stage::Splitting { .. } => "splitting",
            Stage::SplitDone => "split_done",
            Stage::Account => "account",
            Stage::Writing { .. } | Stage::Finishing => "installing",
            Stage::Installed { .. } => "installed",
            Stage::Failed { .. } => "failed",
            Stage::SplitStopped { .. } => "split_stopped",
        };
        let mut device = json!(self.device);
        // The model's name comes with the board data; until then there is none.
        device["name"] = json!(self.target.as_ref().map(|t| t.device_name.clone()));
        let storage = self.storage.as_ref().map(|s| {
            json!({"total_bytes": s.total_bytes(), "ios_bytes": s.ios_bytes, "ios_used_bytes": s.ios_used_bytes,
                   "outside_bytes": s.outside_bytes, "outside": s.outside})
        });
        let mut view = json!({
            "screen": screen,
            "system": self.target.as_ref().map(|t| t.system.clone()).or_else(|| self.system.clone()),
            "supported": self.target.as_ref().map(|t| t.supported),
            "device": device,
            "storage": storage,
            "welcome": Value::Null, "split": Value::Null, "splitting": Value::Null, "account": Value::Null,
            "installing": Value::Null, "installed": Value::Null, "failed": Value::Null, "split_stopped": Value::Null,
        });
        match &self.stage {
            Stage::Welcome => view["welcome"] = json!({"checked": self.checked()}),
            Stage::Split { refused } => {
                if let (Some(l), Some(storage)) = (self.limits(), self.storage.as_ref()) {
                    // Above recommended_max_ios_bytes (and up to max_ios_bytes) the
                    // system gets less than its release recommends: allowed, and
                    // the screen is to ask first (below_recommended, at the
                    // suggested size).
                    let recommended_max = l.recommended_max(storage.total_bytes(), storage.sector);
                    view["split"] = json!({"min_ios_bytes": l.min, "max_ios_bytes": l.max, "suggested_ios_bytes": l.suggested,
                                           "needed_bytes": l.needed, "recommended_bytes": l.recommended,
                                           "recommended_max_ios_bytes": recommended_max,
                                           "below_recommended": l.suggested > recommended_max,
                                           "fits": l.fits, "refused": refused});
                }
            }
            Stage::Splitting { target_ios_bytes, operation } => {
                let op = self.operation.as_ref().filter(|op| Some(&op.id) == operation.as_ref());
                let at = op.map_or(SplitStep::Check, |op| op.step);
                let grows = self.storage.as_ref().is_some_and(|s| *target_ios_bytes > s.ios_bytes);
                let state = |step: SplitStep| match step.cmp(&at) {
                    std::cmp::Ordering::Less => "done",
                    std::cmp::Ordering::Equal => "active",
                    std::cmp::Ordering::Greater => "pending",
                };
                let os = &self.device.os;
                let resize = if grows { format!("Grow {os}") } else { format!("Shrink {os}") };
                let quiet = op.and_then(|op| op.confirmed_seconds_ago);
                // I2.1b: the bar's parts and what is released.
                let progress = op.and_then(|op| op.progress).filter(|_| !grows).map(|p| {
                    let (done, running) = p.fractions();
                    json!({"released_fraction": done, "running_fraction": running, "percent": p.percent(), "released": p.released_text()})
                });
                view["splitting"] = json!({
                    "target_ios_bytes": target_ios_bytes,
                    "steps": [{"title": "Check storage", "state": state(SplitStep::Check)},
                              {"title": resize, "state": state(SplitStep::Resize)},
                              {"title": "Check the result", "state": state(SplitStep::Verify)}],
                    "confirmed_seconds_ago": quiet.map(|s| s.round() as u64),
                    "elapsed_seconds": op.map_or(0, |op| op.elapsed_seconds.round() as u64),
                    "reconnecting": quiet.is_some_and(|s| s > QUIET_SECONDS),
                    "progress": progress,
                    "continuing": self.continuing,
                });
            }
            Stage::Account => {
                let erases = self.storage.as_ref().map(|s| s.outside.clone()).unwrap_or_default();
                view["account"] = json!({"user": self.target.as_ref().map(|t| t.user.clone()), "download": self.downloads, "erases": erases});
            }
            Stage::Writing { percent } => view["installing"] = json!({"phase": "writing", "percent": percent}),
            Stage::Finishing => view["installing"] = json!({"phase": "finishing", "percent": 100}),
            Stage::Installed { seconds } => view["installed"] = json!({"seconds": (seconds * 10.0).round() / 10.0}),
            Stage::Failed { message, detail } => view["failed"] = json!({"message": message, "detail": detail}),
            Stage::SplitStopped { record } => {
                let system = self.target.as_ref().map(|t| t.system.clone()).or_else(|| self.system.clone()).unwrap_or_else(|| "the system".into());
                let text = orchard_flow::resume::stopped_text(record, false, orchard_flow::resume::LogWord::Share, &system);
                let text = text.replace("iPadOS", &self.device.os).replace("iPad", &self.device.kind);
                view["split_stopped"] = json!({"message": text, "detail": record.step_text().map(|t| t.replace("iPadOS", &self.device.os))});
            }
            _ => {}
        }
        view
    }
}

struct Limits {
    min: Option<u64>,
    max: u64,
    suggested: u64,
    needed: u64,
    /// The release's recommendation, never below `needed`.
    recommended: u64,
    fits: bool,
}

impl Limits {
    /// The largest iOS size that leaves the system its recommendation.
    fn recommended_max(&self, total: u64, sector: u64) -> u64 {
        align_down(total.saturating_sub(self.recommended), sector)
    }
}

fn align_down(value: u64, step: u64) -> u64 {
    value / step.max(1) * step.max(1)
}

fn align_up(value: u64, step: u64) -> u64 {
    value.div_ceil(step.max(1)) * step.max(1)
}

/// The least space the system needs after iOS: the boot partition, a root
/// partition that holds what the release unpacks with a quarter to spare and
/// is never under the release's minimum (`minimum_bytes`; 10 GB in all where
/// it declares none), and the megabytes alignment can cost.
pub fn needed_bytes(image_expanded: u64, layer_expanded: u64, minimum_bytes: Option<u64>) -> u64 {
    let root = root_floor(minimum_bytes).max((image_expanded + layer_expanded) / 4 * 5);
    BOOT_BYTES + root + 2 * MIB
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Device {
        Device { name: "iPhone".into(), kind: "iPhone".into(), os: "iOS".into() }
    }

    fn target() -> Target {
        Target { system: "Omarchy A".into(), device_name: "iPhone XR".into(), supported: true, user: "tablet".into(), needed_bytes: needed_bytes(3_339_198_464, 26_815_994, None), recommended_bytes: None, download_bytes: 0 }
    }

    fn storage(ios: u64, outside: u64) -> Storage {
        Storage { revision: "r1".into(), sector: 4096, ios_bytes: ios * GB, ios_used_bytes: 41 * GB, ios_min_bytes: Some(44 * GB), outside_bytes: outside * GB, outside: vec![], issue: None }
    }

    fn operation(status: OperationStatus) -> Operation {
        Operation { id: "op".into(), status, message: None, target_ios_bytes: 96 * GB, step: SplitStep::Resize, elapsed_seconds: 12.0, confirmed_seconds_ago: Some(4.0), progress: None }
    }

    fn at_split(ios: u64, outside: u64) -> Flow {
        let mut flow = Flow::new(device());
        let effects = flow.handle(Event::Target(target())).unwrap();
        assert_eq!(effects, [Effect::Downloads(true)], "downloads start as soon as the device is known to be supported");
        flow.handle(Event::Storage { storage: storage(ios, outside), operation: None }).unwrap();
        assert_eq!(flow.view()["welcome"]["checked"], true);
        flow.handle(Event::Continue).unwrap();
        flow
    }

    fn account() -> Account {
        Account { password: "correct horse".into(), pin: "123456".into() }
    }

    fn interrupted(restarts: u32, approved: u64, splittable: u64) -> orchard_flow::SplitRecord {
        orchard_flow::SplitRecord {
            running: false,
            interrupted: true,
            approved_apfs_bytes: approved,
            splittable_bytes: splittable,
            apfs_bytes: splittable - 10 * GB,
            step: Some((34, 196, splittable - 10 * GB, splittable - 10 * GB - 100 * MIB)),
            restarts,
            route: None,
        }
    }

    #[test]
    fn reopened_after_a_restart_the_split_goes_on_at_the_approved_size() {
        let mut flow = Flow::new(device());
        let s = storage(128, 0);
        let total = s.total_bytes();
        flow.handle(Event::Record(Some(interrupted(1, 96 * GB, total)))).unwrap();
        let effects = flow.handle(Event::Storage { storage: s, operation: Some(operation(OperationStatus::Stopped)) }).unwrap();
        assert!(matches!(flow.stage, Stage::Splitting { target_ios_bytes, .. } if target_ios_bytes == 96 * GB), "{:?}", flow.stage);
        assert!(flow.continuing);
        assert!(effects.iter().any(|e| matches!(e, Effect::Split { ios_bytes, .. } if *ios_bytes == 96 * GB)));
        assert_eq!(flow.view()["splitting"]["continuing"], true);
    }

    #[test]
    fn reopened_after_the_second_restart_at_one_step_it_stops() {
        let mut flow = Flow::new(device());
        let s = storage(128, 0);
        let total = s.total_bytes();
        flow.handle(Event::Record(Some(interrupted(2, 96 * GB, total)))).unwrap();
        let effects = flow.handle(Event::Storage { storage: s, operation: Some(operation(OperationStatus::Stopped)) }).unwrap();
        assert!(matches!(flow.stage, Stage::SplitStopped { .. }));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Split { .. })));
        let view = flow.view();
        assert_eq!(view["screen"], "split_stopped");
        assert!(view["split_stopped"]["message"].as_str().unwrap().contains("restarted twice at the same point"), "{view}");
        // Not interrupted (finished, or stopped for another reason): the welcome as always.
        let mut flow = Flow::new(device());
        flow.handle(Event::Record(Some(orchard_flow::SplitRecord { interrupted: false, ..interrupted(2, 96 * GB, total) }))).unwrap();
        flow.handle(Event::Storage { storage: storage(128, 0), operation: None }).unwrap();
        assert_eq!(flow.stage, Stage::Welcome);
    }

    #[test]
    fn the_welcome_is_left_only_once_everything_is_known() {
        let mut flow = Flow::new(device());
        assert!(flow.handle(Event::Storage { storage: storage(128, 0), operation: None }).unwrap().is_empty());
        let view = flow.view();
        assert_eq!((view["screen"].clone(), view["welcome"]["checked"].clone(), view["device"]["name"].clone()), ("welcome".into(), false.into(), serde_json::Value::Null));
        assert!(flow.handle(Event::Continue).is_err());
        flow.handle(Event::Target(target())).unwrap();
        assert_eq!(flow.view()["welcome"]["checked"], true);
        flow.handle(Event::Continue).unwrap();
        assert_eq!(flow.stage, Stage::Split { refused: None });
        let view = flow.view();
        assert_eq!((view["device"]["name"].clone(), view["supported"].clone()), ("iPhone XR".into(), true.into()));
    }

    #[test]
    fn an_unsupported_device_downloads_nothing() {
        let mut flow = Flow::new(device());
        flow.handle(Event::Storage { storage: storage(128, 0), operation: None }).unwrap();
        let effects = flow.handle(Event::Target(Target { supported: false, ..target() })).unwrap();
        assert!(effects.is_empty());
        assert_eq!(flow.view()["screen"], "unsupported");
    }

    #[test]
    fn the_divider_starts_at_half_or_at_the_existing_split() {
        let view = at_split(128, 0).view();
        assert_eq!(view["split"]["suggested_ios_bytes"], 64 * GB);
        assert_eq!(view["split"]["fits"], false);
        assert_eq!(view["split"]["min_ios_bytes"], align_up(45 * GB, 4096));
        let view = at_split(96, 32).view();
        assert_eq!(view["split"]["suggested_ios_bytes"], 96 * GB);
        assert_eq!(view["split"]["fits"], true);
        assert_eq!(view["storage"]["total_bytes"], 128 * GB);
    }

    #[test]
    fn a_full_device_has_no_room() {
        let mut flow = at_split(128, 0);
        flow.storage.as_mut().unwrap().ios_min_bytes = Some(124 * GB);
        let split = &flow.view()["split"];
        assert!(split["max_ios_bytes"].as_u64() < split["min_ios_bytes"].as_u64(), "not enough free space");
        assert!(flow.handle(Event::Split { ios_bytes: 110 * GB }).is_err());
    }

    #[test]
    fn a_split_pauses_the_downloads_and_ends_with_the_engines_word() {
        let mut flow = at_split(128, 0);
        let effects = flow.handle(Event::Split { ios_bytes: 96 * GB }).unwrap();
        assert_eq!(effects[0], Effect::Downloads(false));
        assert!(matches!(&effects[1], Effect::Split { ios_bytes, revision, .. } if *ios_bytes == 96 * GB && revision == "r1"));
        // An old operation's report before the engine named this one decides nothing.
        flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(operation(OperationStatus::Completed)) }).unwrap();
        assert!(matches!(flow.stage, Stage::Splitting { .. }));
        flow.handle(Event::SplitStarted("op".into())).unwrap();
        flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(operation(OperationStatus::Running)) }).unwrap();
        let view = flow.view();
        assert_eq!(view["splitting"]["steps"][1]["state"], "active");
        assert_eq!(view["splitting"]["steps"][1]["title"], "Shrink iOS");
        assert_eq!(view["splitting"]["reconnecting"], false);
        let effects = flow.handle(Event::Storage { storage: storage(96, 32), operation: Some(operation(OperationStatus::Completed)) }).unwrap();
        assert_eq!((flow.stage.clone(), effects), (Stage::SplitDone, vec![Effect::Downloads(true)]));
        flow.handle(Event::Continue).unwrap();
        assert_eq!(flow.stage, Stage::Account);
    }

    #[test]
    fn a_refused_or_stopped_split_returns_to_the_split_screen_with_the_reason() {
        let mut flow = at_split(128, 0);
        flow.handle(Event::Split { ios_bytes: 96 * GB }).unwrap();
        let effects = flow.handle(Event::SplitRefused("Storage changed.".into())).unwrap();
        assert_eq!(effects, [Effect::Downloads(true)]);
        assert_eq!(flow.view()["split"]["refused"], "Storage changed.");
        flow.handle(Event::Split { ios_bytes: 96 * GB }).unwrap();
        flow.handle(Event::SplitStarted("op".into())).unwrap();
        let stopped = Operation { message: Some("APFS refused.".into()), ..operation(OperationStatus::Stopped) };
        flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(stopped) }).unwrap();
        assert_eq!(flow.stage, Stage::Split { refused: Some("APFS refused.".into()) });
    }

    #[test]
    fn a_split_found_running_is_followed() {
        let mut flow = Flow::new(device());
        let effects = flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(operation(OperationStatus::Running)) }).unwrap();
        assert_eq!(effects, [Effect::Downloads(false)]);
        assert!(flow.handle(Event::Target(target())).unwrap().is_empty(), "downloads rest while the split runs");
        assert_eq!(flow.stage, Stage::Splitting { target_ios_bytes: 96 * GB, operation: Some("op".into()) });
    }

    #[test]
    fn a_quiet_split_shows_as_reconnecting() {
        let mut flow = at_split(128, 0);
        flow.handle(Event::Split { ios_bytes: 96 * GB }).unwrap();
        flow.handle(Event::SplitStarted("op".into())).unwrap();
        let quiet = Operation { confirmed_seconds_ago: Some(40.0), ..operation(OperationStatus::Running) };
        flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(quiet) }).unwrap();
        assert_eq!(flow.view()["splitting"]["reconnecting"], true);
    }

    #[test]
    fn a_measured_shrink_shows_its_progress() {
        let mut flow = at_split(128, 0);
        flow.handle(Event::Split { ios_bytes: 96 * GB }).unwrap();
        flow.handle(Event::SplitStarted("op".into())).unwrap();
        // Not measured yet: no bar, the steps as before.
        flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(operation(OperationStatus::Running)) }).unwrap();
        assert!(flow.view()["splitting"]["progress"].is_null());
        let progress = orchard_flow::SplitProgress {
            before_bytes: 128 * GB,
            target_bytes: 96 * GB,
            measured_bytes: 128 * GB - 12_400_000_000,
            step_target_bytes: Some(128 * GB - 14_500_000_000),
            step_from_bytes: None,
            confirmed_at: None,
            started_at: None,
            step_started_at: None,
        };
        let measured = Operation { progress: Some(progress), ..operation(OperationStatus::Running) };
        flow.handle(Event::Storage { storage: storage(128, 0), operation: Some(measured) }).unwrap();
        let view = flow.view();
        let p = &view["splitting"]["progress"];
        assert_eq!(p["released"], "12.4 of 32 GB released");
        assert_eq!(p["percent"], 38);
        assert!((p["released_fraction"].as_f64().unwrap() - 0.3875).abs() < 1e-6);
        assert!((p["running_fraction"].as_f64().unwrap() - 2.1 / 32.).abs() < 1e-6);
    }

    #[test]
    fn keeping_needs_room_and_install_needs_the_downloads() {
        let mut flow = at_split(128, 0);
        assert!(flow.handle(Event::Keep).is_err());
        let mut flow = at_split(96, 32);
        flow.handle(Event::Keep).unwrap();
        assert_eq!(flow.view()["account"]["download"], "downloading");
        assert!(flow.handle(Event::Install(account())).is_err());
        flow.handle(Event::Downloads(Downloads::Ready)).unwrap();
        assert!(flow.handle(Event::Install(Account { pin: "12345".into(), ..account() })).is_err());
        assert!(flow.handle(Event::Install(Account { password: "short".into(), ..account() })).is_err());
        assert_eq!(flow.handle(Event::Install(account())).unwrap(), [Effect::Install(account())]);
        flow.handle(Event::Progress(64)).unwrap();
        assert_eq!(flow.view()["installing"], serde_json::json!({"phase": "writing", "percent": 64}));
        flow.handle(Event::FinishingUp).unwrap();
        flow.handle(Event::Installed { seconds: 60.44 }).unwrap();
        assert_eq!(flow.view()["installed"]["seconds"], 60.4);
    }

    #[test]
    fn a_failed_install_can_be_tried_again() {
        let mut flow = at_split(96, 32);
        flow.handle(Event::Keep).unwrap();
        flow.handle(Event::Downloads(Downloads::Ready)).unwrap();
        flow.handle(Event::Install(account())).unwrap();
        flow.handle(Event::InstallFailed { message: "m".into(), detail: "d".into() }).unwrap();
        assert_eq!(flow.view()["failed"]["detail"], "d");
        assert_eq!(flow.handle(Event::Retry).unwrap(), [Effect::Downloads(true)]);
        assert_eq!(flow.stage, Stage::Account);
    }

    #[test]
    fn a_download_that_cannot_finish_is_said_on_the_account_screen() {
        let mut flow = at_split(96, 32);
        flow.handle(Event::DownloadFailed("SHA-256 is x".into())).unwrap();
        assert_eq!(flow.stage, Stage::Split { refused: None }, "the split goes on");
        flow.handle(Event::Keep).unwrap();
        assert_eq!(flow.view()["failed"]["detail"], "SHA-256 is x");
        flow.handle(Event::Retry).unwrap();
        assert_eq!((flow.stage.clone(), flow.broken.clone()), (Stage::Account, None));
    }

    #[test]
    fn partitions_after_ios_are_replaced_by_a_split_and_listed_before_an_install() {
        let mut flow = at_split(64, 64);
        flow.storage.as_mut().unwrap().outside = vec![Outside { id: "p2".into(), name: "BOOT".into(), filesystem: "FAT32".into(), bytes: 1 << 30 }];
        let effects = flow.handle(Event::Split { ios_bytes: 80 * GB }).unwrap();
        assert!(matches!(&effects[1], Effect::Split { replacing, .. } if replacing == &["p2".to_string()]));
        let mut flow = at_split(64, 64);
        flow.storage.as_mut().unwrap().outside = vec![Outside { id: "p2".into(), name: "BOOT".into(), filesystem: "FAT32".into(), bytes: 1 << 30 }];
        flow.handle(Event::Keep).unwrap();
        assert_eq!(flow.view()["account"]["erases"][0]["name"], "BOOT");
    }

    #[test]
    fn the_system_needs_boot_and_the_releases_smallest_root() {
        // Nothing declared: 10 GB in all.
        assert_eq!(needed_bytes(3_339_198_464, 26_815_994, None), 10_000_000_000 + 2 * MIB);
        // Omarchy A's 6 GB root and a 512 MiB boot partition.
        assert_eq!(needed_bytes(3_339_198_464, 26_815_994, Some(6_000_000_000)), 6_000_000_000 + (512 << 20) + 2 * MIB);
        // What the release unpacks, with a quarter to spare, where that is more.
        assert_eq!(needed_bytes(8 << 30, 0, Some(6_000_000_000)), (10 << 30) + (512 << 20) + 2 * MIB);
    }

    /// A 16 GB phone with 8 GB to spare, and Omarchy A's release: the split
    /// fits, below the 16 GB it recommends, and goes on.
    #[test]
    fn below_the_recommendation_the_split_goes_on() {
        let mut flow = Flow::new(device());
        let target = Target { needed_bytes: needed_bytes(3_339_198_464, 26_815_994, Some(6_000_000_000)), recommended_bytes: Some(16 * GB), ..target() };
        flow.handle(Event::Target(target)).unwrap();
        let storage = Storage { ios_bytes: 16 * GB, ios_used_bytes: 6 * GB, ios_min_bytes: Some(7 * GB), outside_bytes: 0, ..storage(16, 0) };
        flow.handle(Event::Storage { storage, operation: None }).unwrap();
        flow.handle(Event::Continue).unwrap();
        let split = flow.view()["split"].clone();
        assert_eq!(split["recommended_bytes"], 16 * GB);
        assert_eq!(split["below_recommended"], true);
        let ios = 8 * GB;
        assert!(ios > split["recommended_max_ios_bytes"].as_u64().unwrap() && ios <= split["max_ios_bytes"].as_u64().unwrap());
        let effects = flow.handle(Event::Split { ios_bytes: ios }).unwrap();
        assert!(effects.iter().any(|e| matches!(e, Effect::Split { .. })));
    }
}
