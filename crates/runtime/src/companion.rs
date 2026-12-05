//! Talks to the companion's helper on an iPad running iPadOS with the
//! companion overlay (companion/PROTOCOL.md), through usbmux. Reports the
//! storage layout and the split's progress to the flow as events.
use crate::usbmux;
use orchard_cache::{Code, Error, Result};
use orchard_flow::{Device, Event, HeldSnapshot, Layout, Partition, SplitProgress, SplitStage};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub const PORT: u16 = 49720;
const PROTOCOL: u64 = 1;
const PING: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_secs(5);
/// How long removing a system snapshot may take before the installer reads
/// the storage again instead (the helper allows itself 120 s).
const SNAPSHOT_REMOVAL: Duration = Duration::from_secs(150);

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::Network, message.into())
}

/// A connection to the helper.
pub struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

/// What the helper says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub ecid: Option<String>,
    pub machine: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoragePartition {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(rename = "firstLBA")]
    pub first_lba: i64,
    #[serde(rename = "lastLBA")]
    pub last_lba: i64,
    pub contents: String,
}

/// resize-apfs's `StorageLayout`, the parts the installer uses.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageLayout {
    pub revision: String,
    pub sector_size: i64,
    #[serde(rename = "lastUsableLBA")]
    pub last_usable_lba: i64,
    pub partitions: Vec<StoragePartition>,
    #[serde(rename = "backingPartitionID")]
    pub backing_partition_id: String,
    pub container_bytes: i64,
    pub allocated_bytes: i64,
    pub minimum_container_bytes: Option<i64>,
    #[serde(default)]
    pub issue: Option<String>,
    /// The system snapshot that can hold APFS's minimum up (iOS 12-14).
    #[serde(default)]
    pub system_snapshot: Option<SystemSnapshot>,
    #[serde(skip)]
    backing: Option<usize>,
}

/// resize-apfs's `SystemSnapshot`: iOS's update snapshot or checkra1n's
/// orig-fs on iOS 12-14, whose blocks stay where they are, so APFS can't
/// shrink below them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemSnapshot {
    pub name: String,
    pub present: bool,
    pub removable: bool,
    /// How much it raises APFS's minimum, as resize-apfs estimates it.
    #[serde(default)]
    pub held_bytes: Option<i64>,
    #[serde(default)]
    pub mounted_as_system: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    #[serde(default)]
    pub id: Option<String>,
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
    /// The plan it carries out.
    #[serde(default)]
    pub plan: Option<OperationPlan>,
    /// Index into `plan.steps` of the step currently running.
    #[serde(default)]
    pub step_index: Option<usize>,
    /// Seconds since Apple's 2001 reference date when the operation began.
    #[serde(default)]
    pub started_at: Option<f64>,
    /// Seconds since Apple's 2001 reference date when `observed_capacity_bytes`
    /// was measured.
    #[serde(default)]
    pub observed_at: Option<f64>,
    /// Latest APFS container capacity observed by the helper.
    #[serde(default)]
    pub observed_capacity_bytes: Option<i64>,
    /// Current stepwise APFS shrink metadata, decoded tolerantly so partial or
    /// changed optional telemetry can never reject a valid snapshot.
    #[serde(default)]
    pub apfs_step: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationPlan {
    #[serde(default)]
    pub target_bytes: Option<i64>,
    #[serde(default)]
    pub before: Option<Value>,
    #[serde(default)]
    pub steps: Option<Value>,
}

impl Operation {
    /// Target APFS container size in bytes, when present and non-negative.
    pub fn target_bytes(&self) -> Option<i64> {
        self.plan.as_ref()?.target_bytes.filter(|&b| b >= 0)
    }

    fn current_step_name(&self) -> Option<&str> {
        let steps = self.plan.as_ref()?.steps.as_ref()?.as_array()?;
        let index = self.step_index?;
        steps.get(index)?.as_str()
    }

    /// Observed APFS shrink progress from the helper's operation snapshot.
    /// Tolerates missing, null, partial, or unexpected optional fields.
    pub fn split_progress(&self) -> Option<SplitProgress> {
        let plan = self.plan.as_ref()?;
        let target = plan.target_bytes.filter(|&b| b >= 0)?;
        let before = plan
            .before
            .as_ref()
            .and_then(|v| v.get("containerBytes"))
            .and_then(Value::as_i64)
            .filter(|&b| b > 0)?;
        if before <= target {
            return None;
        }
        let total_bytes = (before - target) as u64;
        let current = self
            .observed_capacity_bytes
            .filter(|&b| b >= 0)
            .unwrap_or(before)
            .clamp(target, before);
        let released_bytes = (before - current) as u64;
        let step = self
            .apfs_step
            .as_ref()
            .and_then(|v| v.get("number"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0);
        let planned_steps = self
            .apfs_step
            .as_ref()
            .and_then(|v| v.get("plannedCount"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .map(|p| step.map_or(p, |s| p.max(s)))
            .filter(|&n| n > 0);
        let finishing_step = matches!(
            self.current_step_name(),
            Some("verifyAPFS" | "shrinkPartition" | "verifyPartition" | "verifyLayout")
        );
        let stage = if finishing_step || released_bytes >= total_bytes {
            SplitStage::Finishing
        } else {
            SplitStage::Shrinking
        };
        let elapsed_secs = match (self.started_at, self.observed_at) {
            (Some(start), Some(obs)) if start.is_finite() && obs.is_finite() && obs >= start => {
                Some((obs - start).floor() as u64)
            }
            _ => None,
        };
        let (rate_elapsed_secs, rate_released_bytes) = match elapsed_secs {
            Some(secs) => (Some(secs), Some(released_bytes)),
            None => (None, None),
        };
        let target_ipados_gb = Some((target as f64 / 1e9).round() as u32);
        Some(SplitProgress {
            released_bytes,
            total_bytes,
            target_ipados_gb,
            step,
            planned_steps,
            stage,
            rate_elapsed_secs,
            rate_released_bytes,
            elapsed_secs,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub layout: StorageLayout,
    pub operation: Option<Operation>,
}

impl Snapshot {
    fn parse(raw: Value) -> Result<Snapshot> {
        let mut snapshot: Snapshot =
            serde_json::from_value(raw.clone()).map_err(|e| fail(format!("unreadable snapshot: {e}")))?;
        snapshot.layout = snapshot.layout.resolve(&raw["layout"])?;
        Ok(snapshot)
    }
}

impl StorageLayout {
    /// The numbers the split is sized from, for the run log.
    pub fn describe(&self) -> String {
        let snapshot = match &self.system_snapshot {
            None => "none reported".to_owned(),
            Some(s) => format!(
                "{} (present {}, removable {}, holds {:?} bytes, iPadOS runs from it {:?})",
                s.name, s.present, s.removable, s.held_bytes, s.mounted_as_system
            ),
        };
        format!(
            "storage: splittable {} bytes, APFS container {} bytes, allocated {} bytes, APFS minimum {:?} bytes; system snapshot: {snapshot}",
            self.splittable_bytes(),
            self.container_bytes,
            self.allocated_bytes,
            self.minimum_container_bytes
        )
    }

    fn apfs(&self) -> Option<&StoragePartition> {
        self.backing.map(|i| &self.partitions[i])
    }

    fn resolve(mut self, raw: &Value) -> Result<StorageLayout> {
        let ids: Vec<String> = raw["partitions"]
            .as_array()
            .map(|a| a.iter().map(|p| p["id"].as_str().unwrap_or_default().to_owned()).collect())
            .unwrap_or_default();
        self.backing = ids.iter().position(|id| *id == self.backing_partition_id);
        if self.apfs().is_none_or(|p| p.kind != "apfs") || self.sector_size <= 0 {
            return Err(fail("the companion's layout has no APFS container"));
        }
        Ok(self)
    }

    /// Bytes from the start of iPadOS's container to the end of the disk:
    /// what is split between iPadOS and Omarchy A.
    pub fn splittable_bytes(&self) -> i64 {
        let apfs = self.apfs().unwrap();
        (self.last_usable_lba - apfs.first_lba + 1) * self.sector_size
    }

    /// The flow's view: iPadOS uses what APFS has allocated, and keeps at
    /// least what APFS reports as its smallest size (more than it uses where
    /// a system snapshot holds blocks); everything after it becomes Omarchy A's.
    pub fn flow_layout(&self) -> Layout {
        let gb = |b: i64| (b.max(0) as f64 / 1e9).round() as u32;
        let up = |b: i64| (b.max(0) as f64 / 1e9).ceil() as u32;
        let apfs = self.apfs().unwrap();
        let floor = self.allocated_bytes.max(self.minimum_container_bytes.unwrap_or(0));
        // A snapshot can't hold more than APFS's minimum keeps above what is
        // allocated. Reported so after its removal (resize-apfs's engine can
        // answer its scan from before), it is gone: APFS's own minimum decides.
        let stale = |s: &&SystemSnapshot| match (self.minimum_container_bytes, s.held_bytes) {
            (Some(minimum), Some(held)) => held > minimum - self.allocated_bytes + 1_000_000_000,
            _ => false,
        };
        let snapshot = self.system_snapshot.as_ref().filter(|s| s.present).filter(|s| !stale(s)).map(|s| HeldSnapshot {
            name: s.name.clone(),
            held_gb: s.held_bytes.map(gb),
            removable: s.removable,
            runs_from: s.mounted_as_system == Some(true),
            // APFS's minimum without what the snapshot holds, never below
            // what iPadOS has allocated (resize-apfs's estimate, rounded up).
            floor_after_gb: match (self.minimum_container_bytes, s.held_bytes) {
                (Some(minimum), Some(held)) => Some(up(self.allocated_bytes.max(minimum - held))),
                _ => None,
            },
        });
        let outside = self
            .partitions
            .iter()
            .filter(|p| p.first_lba > apfs.last_lba)
            .map(|p| Partition {
                name: p.name.clone(),
                filesystem: p.contents.clone(),
                gb: gb((p.last_lba - p.first_lba + 1) * self.sector_size),
            })
            .collect();
        Layout {
            total_gb: gb(self.splittable_bytes()),
            ipados_gb: gb((apfs.last_lba - apfs.first_lba + 1) * self.sector_size),
            ipados_used_gb: up(self.allocated_bytes),
            ipados_floor_gb: up(floor),
            snapshot,
            outside,
            outside_bytes: (self.splittable_bytes() - (apfs.last_lba - apfs.first_lba + 1) * self.sector_size).max(0) as u64,
            splittable_bytes: self.splittable_bytes().max(0) as u64,
            ipados_container_bytes: self.container_bytes.max(0) as u64,
        }
    }

    /// The partitions after APFS: the split removes them all (the user
    /// approved erasing them), leaving iPadOS and free space after it.
    pub fn following(&self) -> Vec<String> {
        let apfs = self.apfs().unwrap();
        self.partitions.iter().filter(|p| p.first_lba > apfs.last_lba).map(|p| p.id.clone()).collect()
    }

    /// Whether the storage is already split with this container size: APFS
    /// and its partition both have it, and only free space follows. APFS
    /// shrunk while its partition kept the old size (a split that ended
    /// between the two) is not: the partition still holds Omarchy A's space.
    pub fn split_as(&self, apfs_bytes: i64) -> bool {
        let apfs = self.apfs().unwrap();
        self.following().is_empty()
            && self.container_bytes == apfs_bytes
            && (apfs.last_lba - apfs.first_lba + 1) * self.sector_size == apfs_bytes
    }

    /// The container size that leaves `omarchy_gb` for Omarchy A.
    pub fn apfs_bytes_for(&self, omarchy_gb: u32) -> Result<i64> {
        let bytes = self.splittable_bytes() - i64::from(omarchy_gb) * 1_000_000_000;
        let floor = self.allocated_bytes.max(self.minimum_container_bytes.unwrap_or(0));
        if bytes < floor {
            return Err(Error::new(Code::InvalidInput, "iPadOS can't give up that much space"));
        }
        Ok(bytes / self.sector_size * self.sector_size)
    }
}

impl Client {
    /// Connects to the helper of the device with this UDID and proves the
    /// overlay's token.
    pub fn connect(socket: &Path, udid: &str, token: &str) -> Result<(Client, Hello)> {
        let stream = usbmux::connect(socket, udid, PORT)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut client = Client { reader: BufReader::new(stream.try_clone()?), stream };
        let hello = client.request(json!({"hello": {"token": token, "protocol": PROTOCOL}}))?;
        if hello["protocol"].as_u64() != Some(PROTOCOL) {
            return Err(fail("the companion speaks another protocol version"));
        }
        let ecid = hello["ecid"].as_str().map(crate::ecid_key);
        let machine = hello["machine"].as_str().unwrap_or_default().to_owned();
        Ok((client, Hello { ecid, machine }))
    }

    fn request(&mut self, body: Value) -> Result<Value> {
        let mut line = body.to_string().into_bytes();
        line.push(b'\n');
        self.stream.write_all(&line)?;
        let mut answer = String::new();
        if self.reader.read_line(&mut answer)? == 0 {
            return Err(fail("the companion closed the connection"));
        }
        let value: Value = serde_json::from_str(&answer).map_err(|_| fail("the companion's answer is not JSON"))?;
        if let Some(ok) = value.get("ok") {
            return Ok(ok.clone());
        }
        let message = value["error"]["message"].as_str().unwrap_or("the companion refused the request");
        Err(Error::new(Code::InvalidInput, message.to_owned()))
    }

    /// The helper's log (read-only).
    pub fn log(&mut self) -> Result<String> {
        Ok(self.request(json!({"log": {}}))?["text"].as_str().unwrap_or_default().to_owned())
    }

    /// Restart the iPad (the installer quits from the temporary iPadOS).
    pub fn restart(&mut self) -> Result<()> {
        self.request(json!({"restart": {}})).map(drop)
    }

    pub fn ping(&mut self) -> Result<()> {
        self.request(json!({"ping": {}})).map(drop)
    }

    /// The snapshot as the helper sends it (diagnostics).
    pub fn snapshot_raw(&mut self) -> Result<Value> {
        self.request(json!({"snapshot": {}}))
    }

    pub fn snapshot(&mut self) -> Result<Snapshot> {
        let raw = self.request(json!({"snapshot": {}}))?;
        Snapshot::parse(raw)
    }

    /// Removes the system snapshot `name` of the layout `revision` (the one
    /// the user saw) and answers the storage as it is then. The helper
    /// remounts the system volume, removes it and asks APFS for its new
    /// minimum, which can take minutes (resize-apfs#34).
    pub fn remove_snapshot(&mut self, name: &str, revision: &str) -> Result<Snapshot> {
        self.stream.set_read_timeout(Some(SNAPSHOT_REMOVAL))?;
        let raw = self.request(json!({"remove_snapshot": {"name": name, "revision": revision}}));
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(10)));
        Snapshot::parse(raw?)
    }

    /// Renames the system snapshot `name` iPadOS runs from (layout
    /// `revision`) to checkra1n's orig-fs, so iPadOS starts without it; the
    /// helper then restarts the iPad (resize-apfs's `renameSnapshot`).
    pub fn rename_snapshot(&mut self, name: &str, revision: &str) -> Result<()> {
        self.stream.set_read_timeout(Some(SNAPSHOT_REMOVAL))?;
        let raw = self.request(json!({"rename_snapshot": {"name": name, "revision": revision}}));
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(10)));
        raw.map(|_| ())
    }

    fn split_start(&mut self, apfs_bytes: i64, revision: &str, replacing: &[String]) -> Result<Option<String>> {
        let mut body = json!({"apfs_bytes": apfs_bytes, "revision": revision});
        if !replacing.is_empty() {
            body["replacing"] = json!(replacing);
        }
        let ok = self.request(json!({ "split": body }))?;
        Ok(ok.get("operation").and_then(|o| o.get("id")).and_then(Value::as_str).map(str::to_owned))
    }

    pub fn split(&mut self, apfs_bytes: i64, revision: &str, replacing: &[String]) -> Result<()> {
        self.split_start(apfs_bytes, revision, replacing).map(drop)
    }
}

pub enum Job {
    /// The device runs iPadOS: connect to its companion.
    Attach { udid: String, device: Device, token: String },
    /// Split, leaving `omarchy_gb` for Omarchy A.
    Split { omarchy_gb: u32 },
    /// Read the storage again and report it.
    Refresh,
    /// Remove the system snapshot of this name, then report the storage.
    RemoveSnapshot { name: String },
    /// Rename the system snapshot iPadOS runs from; the iPad restarts.
    RenameSnapshot { name: String },
    /// Restart the iPad; answers when the companion took the request (or not).
    Restart(Sender<bool>),
}

/// Starts the companion worker; jobs go in, flow events come out.
/// The helper's log is copied into `logs` while connected.
pub fn spawn(events: Sender<Event>, logs: std::path::PathBuf) -> Sender<Job> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || run(rx, events, logs));
    tx
}

/// The iPad the worker keeps a connection to.
struct Target {
    udid: String,
    device: Device,
    token: String,
}

/// A live connection and what it knows.
struct Session {
    client: Client,
    layout: StorageLayout,
    splitting: bool,
}

/// How often a lost or not yet started companion is tried again.
const RETRY: Duration = Duration::from_secs(2);

/// How often the helper's log is copied while connected.
const LOG_EVERY: Duration = Duration::from_secs(30);

/// Why a split whose outcome the iPad couldn't confirm ended, and what clears
/// it: the iPad refuses every new split until it restarts. Kept for every later
/// refusal, which would otherwise only say that an outcome is unknown.
fn unknown_outcome(op: &Operation) -> Option<String> {
    (op.status == "unknown").then(|| {
        let why = op.message.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("The split stopped.");
        format!("{why} Restart your iPad, then try again.")
    })
}

/// Copies the helper's log to `logs/companion-<udid>.log` (best effort).
fn save_log(client: &mut Client, logs: &Path, udid: &str) {
    match client.log() {
        Ok(text) => {
            let _ = std::fs::create_dir_all(logs);
            let short: String = udid.chars().take(12).collect();
            let _ = std::fs::write(logs.join(format!("companion-{short}.log")), text);
        }
        Err(e) => eprintln!("companion: log: {e}"),
    }
}

/// Tracks an active split (either started by this process or adopted when
/// attaching to a running operation) across disconnects and provides a paired
/// local delta baseline when helper timestamps are absent.
#[derive(Debug, Default)]
struct SplitWatcher {
    watched: Option<(String, Option<String>)>,
    last_progress: Option<SplitProgress>,
    first_sample: Option<(Instant, u64)>,
}

#[derive(Debug, PartialEq, Eq)]
enum SplitOutcome {
    StillRunning { progress: Option<SplitProgress> },
    Completed,
    Stopped { why: String },
    None,
}

impl SplitWatcher {
    fn on_device(&mut self, udid: &str) {
        if self.watched.as_ref().is_some_and(|(u, _)| u != udid) {
            self.clear();
        }
    }

    fn watch(&mut self, udid: &str, operation_id: Option<String>) {
        self.watched = Some((udid.to_owned(), operation_id));
        self.last_progress = None;
        self.first_sample = None;
    }

    fn clear(&mut self) {
        self.watched = None;
        self.last_progress = None;
        self.first_sample = None;
    }

    fn is_watching(&self, udid: &str) -> bool {
        self.watched.as_ref().is_some_and(|(u, _)| u == udid)
    }

    fn matches(&self, udid: &str, op: &Operation) -> bool {
        match &self.watched {
            Some((u, Some(wid))) if u == udid => op.id.as_deref().is_none_or(|oid| oid == wid),
            Some((u, None)) if u == udid => true,
            _ => false,
        }
    }

    fn progress_for(&mut self, op: &Operation, now: Instant) -> Option<SplitProgress> {
        let mut progress = op.split_progress()?;
        if progress.rate_elapsed_secs.is_none() {
            let (first_at, first_released) = *self.first_sample.get_or_insert((now, progress.released_bytes));
            if progress.released_bytes > first_released {
                progress.rate_elapsed_secs = Some(now.saturating_duration_since(first_at).as_secs());
                progress.rate_released_bytes = Some(progress.released_bytes - first_released);
            }
        }
        Some(progress)
    }

    fn handle_snapshot(&mut self, udid: &str, snapshot: &Snapshot, now: Instant) -> SplitOutcome {
        let Some(op) = snapshot.operation.as_ref() else {
            return SplitOutcome::None;
        };
        if self.is_watching(udid) && !self.matches(udid, op) {
            return SplitOutcome::None;
        }
        match op.status.as_str() {
            "completed" => {
                self.clear();
                SplitOutcome::Completed
            }
            "stopped" | "unknown" => {
                let why = unknown_outcome(op)
                    .or_else(|| op.message.clone())
                    .unwrap_or_else(|| "The split stopped.".into());
                self.clear();
                SplitOutcome::Stopped { why }
            }
            "running" => {
                if let Some((_, id_slot)) = &mut self.watched {
                    if id_slot.is_none() {
                        *id_slot = op.id.clone();
                    }
                }
                let progress = self.progress_for(op, now);
                let emitted = match progress {
                    Some(p) if self.last_progress != Some(p) => {
                        self.last_progress = Some(p);
                        Some(p)
                    }
                    _ => None,
                };
                SplitOutcome::StillRunning { progress: emitted }
            }
            _ => SplitOutcome::None,
        }
    }
}

fn run(jobs: Receiver<Job>, events: Sender<Event>, logs: std::path::PathBuf) {
    let socket = Path::new(usbmux::SOCKET);
    let mut target: Option<Target> = None;
    let mut session: Option<Session> = None;
    // Whether the flow has this target's layout (later connections are
    // reconnects), and when to try connecting next.
    let mut announced = false;
    // Any split this worker is watching (started here or adopted on attach):
    // tracked across disconnects until its terminal status is delivered.
    let mut watcher = SplitWatcher::default();
    // A snapshot removal whose answer didn't come (the connection dropped or
    // timed out): the layout is reported again after the reconnect.
    let mut layout_pending = false;
    let mut next_try = Instant::now();
    let mut last_error = String::new();
    let (mut last_ping, mut last_poll) = (Instant::now(), Instant::now());
    let mut last_log = Instant::now();
    loop {
        let job = match jobs.recv_timeout(Duration::from_millis(250)) {
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match job {
            Some(Job::Attach { udid, device, token }) => {
                // The same iPad again (USB noticed it twice): keep the connection.
                let same = target.as_ref().is_some_and(|t| t.udid == udid && t.token == token);
                if !(same && session.is_some()) {
                    if !same {
                        announced = false;
                        watcher.on_device(&udid);
                    }
                    target = Some(Target { udid, device, token });
                    session = None;
                    next_try = Instant::now();
                }
            }
            Some(Job::Split { omarchy_gb }) => {
                let udid = target.as_ref().map(|t| t.udid.clone()).unwrap_or_default();
                let result = session.as_mut().ok_or_else(|| fail("the companion is not connected")).and_then(|s| {
                    let bytes = s.layout.apfs_bytes_for(omarchy_gb)?;
                    let replacing = s.layout.following();
                    // Already split exactly so (only free space after APFS, the
                    // same size, e.g. after an accidental close): nothing to do.
                    if s.layout.split_as(bytes) {
                        watcher.clear();
                        let _ = events.send(Event::SplitFinished { ok: true });
                        return Ok(());
                    }
                    let op_id = s.client.split_start(bytes, &s.layout.revision, &replacing)?;
                    s.splitting = true;
                    watcher.watch(&udid, op_id);
                    last_poll = Instant::now();
                    Ok(())
                });
                if let Err(e) = result {
                    watcher.clear();
                    eprintln!("companion: split: {e}");
                    let fresh = session.as_mut().and_then(|s| s.client.snapshot().ok());
                    let why = fresh.as_ref().and_then(|f| f.operation.as_ref()).and_then(unknown_outcome).unwrap_or_else(|| e.to_string());
                    let _ = events.send(Event::SplitRefused(why));
                    if let (Some(s), Some(fresh)) = (session.as_mut(), fresh) {
                        s.layout = fresh.layout;
                        let _ = events.send(Event::IpadosReady { layout: s.layout.flow_layout() });
                    }
                }
            }
            Some(Job::Restart(done)) => {
                let ok = session.as_mut().is_some_and(|s| s.client.restart().map_err(|e| eprintln!("companion: restart: {e}")).is_ok());
                let _ = done.send(ok);
            }
            Some(Job::RemoveSnapshot { name }) => match session.as_mut() {
                None => {
                    let _ = events.send(Event::SnapshotRefused("The installer lost the connection to your iPad. Try again.".into()));
                }
                Some(s) => {
                    let revision = s.layout.revision.clone();
                    match s.client.remove_snapshot(&name, &revision) {
                        Ok(fresh) => {
                            eprintln!("companion: removed snapshot {name}; {}", fresh.layout.describe());
                            s.layout = fresh.layout;
                            let _ = events.send(Event::IpadosReady { layout: s.layout.flow_layout() });
                        }
                        // The helper's answer: it didn't remove it.
                        Err(e) if e.code == Code::InvalidInput => {
                            eprintln!("companion: remove snapshot: {e}");
                            let _ = events.send(Event::SnapshotRefused(e.to_string()));
                        }
                        // No answer: it may have been removed all the same.
                        // Read the storage again once reconnected.
                        Err(e) => {
                            eprintln!("companion: remove snapshot: {e}; reading the storage again");
                            session = None;
                            layout_pending = true;
                            next_try = Instant::now() + RETRY;
                            let _ = events.send(Event::CompanionLost);
                        }
                    }
                }
            },
            Some(Job::RenameSnapshot { name }) => match session.as_mut() {
                None => {
                    let _ = events.send(Event::SnapshotRefused("The installer lost the connection to your iPad. Try again.".into()));
                }
                Some(s) => {
                    let revision = s.layout.revision.clone();
                    match s.client.rename_snapshot(&name, &revision) {
                        // Renamed; the iPad restarts in a moment and the
                        // companion goes with it.
                        Ok(()) => {
                            eprintln!("companion: renamed snapshot {name}; the iPad restarts");
                            session = None;
                            next_try = Instant::now() + RETRY;
                            let _ = events.send(Event::SnapshotRenamed);
                        }
                        Err(e) if e.code == Code::InvalidInput => {
                            eprintln!("companion: rename snapshot: {e}");
                            let _ = events.send(Event::SnapshotRefused(e.to_string()));
                        }
                        // No answer: it may have been renamed and the iPad be
                        // restarting. The round into DFU mode follows either
                        // way; the next layout says what is left.
                        Err(e) => {
                            eprintln!("companion: rename snapshot: {e}; going on with the restart");
                            session = None;
                            next_try = Instant::now() + RETRY;
                            let _ = events.send(Event::SnapshotRenamed);
                        }
                    }
                }
            },
            Some(Job::Refresh) => match session.as_mut().map(|s| s.client.snapshot().map(|f| (f, s))) {
                Some(Ok((fresh, s))) => {
                    s.layout = fresh.layout;
                    let _ = events.send(Event::IpadosReady { layout: s.layout.flow_layout() });
                }
                // Not answering: as a lost connection (Reconnecting…, then again).
                Some(Err(e)) => {
                    eprintln!("companion: refresh: {e}");
                    session = None;
                    next_try = Instant::now();
                    let _ = events.send(Event::CompanionLost);
                }
                None => {
                    eprintln!("companion: refresh: not connected");
                    let _ = events.send(Event::CompanionLost);
                }
            },
            None => {}
        }
        // Connect, or reconnect after a drop, while there is an iPad to reach.
        if session.is_none() && Instant::now() >= next_try {
            if let Some(t) = &target {
                next_try = Instant::now() + RETRY;
                match open(socket, t) {
                    Ok(Opened::Ready(mut client, snapshot)) => {
                        save_log(&mut client, &logs, &t.udid);
                        last_log = Instant::now();
                        let now = Instant::now();
                        let running = snapshot.operation.as_ref().filter(|o| o.status == "running");
                        let mut splitting = false;
                        if announced {
                            let _ = events.send(Event::CompanionBack);
                            if std::mem::take(&mut layout_pending) {
                                let _ = events.send(Event::IpadosReady { layout: snapshot.layout.flow_layout() });
                            }
                            if watcher.is_watching(&t.udid) || running.is_some() {
                                if !watcher.is_watching(&t.udid) {
                                    watcher.watch(&t.udid, running.and_then(|o| o.id.clone()));
                                }
                                match watcher.handle_snapshot(&t.udid, &snapshot, now) {
                                    SplitOutcome::Completed => {
                                        let _ = events.send(Event::SplitFinished { ok: true });
                                    }
                                    SplitOutcome::Stopped { why } => {
                                        eprintln!("companion: split stopped: {why}");
                                        let _ = events.send(Event::SplitRefused(why));
                                        let _ = events.send(Event::IpadosReady { layout: snapshot.layout.flow_layout() });
                                    }
                                    SplitOutcome::StillRunning { progress } => {
                                        splitting = true;
                                        if let Some(p) = progress {
                                            let _ = events.send(Event::SplitProgress(p));
                                        }
                                    }
                                    SplitOutcome::None => {
                                        splitting = watcher.is_watching(&t.udid);
                                    }
                                }
                            }
                        } else if let Some(op) = running {
                            // A split this run didn't start is running (the
                            // installer was closed during it): adopt and watch it.
                            let target = op.target_bytes().unwrap_or(0);
                            let omarchy_gb = ((snapshot.layout.splittable_bytes() - target).max(0) as f64 / 1e9).round() as u32;
                            watcher.watch(&t.udid, op.id.clone());
                            let _ = events.send(Event::SplitRunning { device: t.device.clone(), omarchy_gb });
                            if let SplitOutcome::StillRunning { progress: Some(p) } = watcher.handle_snapshot(&t.udid, &snapshot, now) {
                                let _ = events.send(Event::SplitProgress(p));
                            }
                            announced = true;
                            splitting = true;
                        } else {
                            let _ = events.send(Event::IpadosReady { layout: snapshot.layout.flow_layout() });
                            announced = true;
                        }
                        session = Some(Session { client, layout: snapshot.layout.clone(), splitting });
                        last_poll = if splitting && snapshot.operation.is_none() { Instant::now() - POLL } else { Instant::now() };
                        last_ping = Instant::now();
                        last_error.clear();
                    }
                    // Not listening yet (still booting) or not reachable: try again.
                    Ok(Opened::NotYet(e)) => {
                        if e != last_error {
                            eprintln!("companion: waiting: {e}");
                            last_error = e;
                        }
                    }
                    // Answers, but can't be used: the flow says so.
                    Ok(Opened::Refused(e)) => {
                        eprintln!("companion: {e}");
                        let _ = events.send(Event::ChainFailed(e));
                        target = None;
                    }
                    Err(e) => eprintln!("companion: {e}"),
                }
            }
        }
        let Some(s) = session.as_mut() else { continue };
        let result = (|| -> Result<()> {
            if last_ping.elapsed() >= PING {
                s.client.ping()?;
                last_ping = Instant::now();
            }
            if last_log.elapsed() >= LOG_EVERY {
                last_log = Instant::now();
                if let Some(t) = &target {
                    save_log(&mut s.client, &logs, &t.udid);
                }
            }
            if s.splitting && last_poll.elapsed() >= POLL {
                last_poll = Instant::now();
                let snapshot = s.client.snapshot()?;
                let udid = target.as_ref().map(|t| t.udid.as_str()).unwrap_or("");
                match watcher.handle_snapshot(udid, &snapshot, Instant::now()) {
                    SplitOutcome::Completed => {
                        s.splitting = false;
                        s.layout = snapshot.layout;
                        let _ = events.send(Event::SplitFinished { ok: true });
                    }
                    SplitOutcome::Stopped { why } => {
                        s.splitting = false;
                        eprintln!("companion: split stopped: {why}");
                        let _ = events.send(Event::SplitRefused(why));
                        // The split is chosen again from the layout as it is now.
                        let fresh = s.client.snapshot()?;
                        s.layout = fresh.layout;
                        let _ = events.send(Event::IpadosReady { layout: s.layout.flow_layout() });
                    }
                    SplitOutcome::StillRunning { progress } => {
                        if let Some(p) = progress {
                            let _ = events.send(Event::SplitProgress(p));
                        }
                    }
                    SplitOutcome::None => {}
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            // Reconnect right away; the device may also freeze for a while
            // during the split, which USB tells the flow about.
            eprintln!("companion: connection lost: {e}");
            session = None;
            next_try = Instant::now();
            let _ = events.send(Event::CompanionLost);
        }
    }
}

enum Opened {
    Ready(Client, Box<Snapshot>),
    NotYet(String),
    Refused(String),
}

/// One connection attempt: checks it is the user's device and reads the
/// layout.
fn open(socket: &Path, t: &Target) -> Result<Opened> {
    let (mut client, hello) = match Client::connect(socket, &t.udid, &t.token) {
        Ok(c) => c,
        Err(e) => return Ok(Opened::NotYet(e.to_string())),
    };
    if hello.ecid.as_deref() != Some(t.device.id.0.as_str()) {
        return Ok(Opened::Refused("the iPad running iPadOS is not the device that was in DFU".into()));
    }
    let snapshot = match client.snapshot() {
        Ok(s) => s,
        Err(e) => return Ok(Opened::NotYet(e.to_string())),
    };
    eprintln!("companion: {}", snapshot.layout.describe());
    if let Some(issue) = &snapshot.layout.issue {
        return Ok(Opened::Refused(issue.clone()));
    }
    Ok(Opened::Ready(client, Box::new(snapshot)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Value {
        // A 32 GB iPad: a small system partition, then APFS to the end.
        json!({
            "layout": {
                "revision": "6F9619FF-8B86-D011-B42D-00C04FC964FF", "diskID": "x", "diskName": "disk0",
                "deviceName": "iPad7,5", "sectorSize": 4096, "totalBlocks": 7_812_500,
                "firstUsableLBA": 6, "lastUsableLBA": 7_812_494,
                "partitions": [
                    {"id": "A", "name": "Other", "bsdName": "disk0s1", "kind": "other", "firstLBA": 6, "lastLBA": 97_655, "typeGUID": "x", "contents": "x"},
                    {"id": "B", "name": "Container", "bsdName": "disk0s2", "kind": "apfs", "firstLBA": 97_656, "lastLBA": 7_812_494, "typeGUID": "x", "contents": "APFS"}
                ],
                "containerID": "c", "backingPartitionID": "B", "containerBytes": 31_600_000_000u64,
                "allocatedBytes": 18_400_000_000u64, "minimumContainerBytes": 20_000_000_000u64,
                "growthSupported": true, "issue": null
            },
            "operation": null
        })
    }

    fn parse(raw: Value) -> Snapshot {
        let mut s: Snapshot = serde_json::from_value(raw.clone()).unwrap();
        s.layout = s.layout.resolve(&raw["layout"]).unwrap();
        s
    }

    #[test]
    fn the_engine_layout_becomes_the_flow_layout() {
        let s = parse(snapshot());
        let l = s.layout.flow_layout();
        assert_eq!((l.total_gb, l.ipados_gb, l.ipados_used_gb), (32, 32, 19), "used is what APFS has allocated");
        assert_eq!(l.ipados_kept_gb(), 20, "iPadOS keeps APFS's minimum");
        assert!(l.outside.is_empty());
        assert!(l.snapshot.is_none());
        assert_eq!(l.max_omarchy_gb(), 10);
    }

    /// Ionuț's iPad Air (J71, iPadOS 12.5.8, checkra1n 0.12.4), as its
    /// companion reported it on 3 December 2026: 12.6 GB allocated, but iPadOS's
    /// update snapshot holds APFS's minimum at 31.7 of 32 GB.
    fn j71_ios12() -> Value {
        let mut raw = snapshot();
        let layout = &mut raw["layout"];
        layout["sectorSize"] = json!(4096);
        layout["lastUsableLBA"] = json!(7_812_494);
        layout["partitions"] = json!([
            {"id": "B", "name": "Container", "bsdName": "disk0s1", "kind": "apfs", "firstLBA": 8, "lastLBA": 7_812_487, "typeGUID": "x", "contents": "APFS"}
        ]);
        layout["containerBytes"] = json!(31_999_918_080u64);
        layout["allocatedBytes"] = json!(12_638_662_656u64);
        layout["minimumContainerBytes"] = json!(31_711_035_392u64);
        layout["systemSnapshot"] = json!({
            "name": "com.apple.os.update-70289BA1F6D56969172F9644158091682F160483",
            "present": true, "removable": true, "heldBytes": 18_998_099_968u64
        });
        raw
    }

    #[test]
    fn a_system_snapshot_is_held_space_not_used_space() {
        let s = parse(j71_ios12());
        assert_eq!(s.layout.splittable_bytes(), 31_999_946_752);
        let l = s.layout.flow_layout();
        assert_eq!((l.total_gb, l.ipados_used_gb, l.ipados_kept_gb(), l.held_gb()), (32, 13, 32, 19), "13 GB used, the rest held");
        assert_eq!(l.max_omarchy_gb(), 0, "no more than APFS can shrink to");
        let snap = l.snapshot.clone().unwrap();
        assert!(snap.removable && !snap.runs_from);
        assert_eq!((snap.held_gb, snap.floor_after_gb), (Some(19), Some(13)));
        assert_eq!(l.max_omarchy_gb_without_snapshot(), Some(17));
        // The split itself never goes below APFS's minimum while it is there.
        assert!(s.layout.apfs_bytes_for(10).is_err());
        assert!(s.layout.describe().contains("allocated 12638662656 bytes, APFS minimum Some(31711035392) bytes"));
    }

    #[test]
    fn once_the_snapshot_is_gone_the_split_has_room() {
        let mut raw = j71_ios12();
        raw["layout"]["minimumContainerBytes"] = json!(12_713_000_960u64);
        raw["layout"]["systemSnapshot"] = Value::Null;
        let s = parse(raw);
        let l = s.layout.flow_layout();
        assert_eq!((l.ipados_used_gb, l.ipados_kept_gb(), l.max_omarchy_gb()), (13, 13, 17));
        assert!(l.snapshot.is_none());
        assert!(s.layout.apfs_bytes_for(17).is_ok());
    }

    /// The J71's answer to remove_snapshot (3 December 2026): APFS's minimum
    /// fell to 13.1 GB, but the engine still listed the snapshot as before.
    #[test]
    fn a_removed_snapshot_reported_as_before_is_gone_by_apfs_minimum() {
        let mut raw = j71_ios12();
        raw["layout"]["allocatedBytes"] = json!(12_642_488_320u64);
        raw["layout"]["minimumContainerBytes"] = json!(13_134_462_976u64);
        raw["layout"]["systemSnapshot"]["heldBytes"] = json!(18_981_322_752u64);
        let s = parse(raw);
        let l = s.layout.flow_layout();
        assert!(l.snapshot.is_none(), "it can't hold 19 GB under a 13.1 GB minimum");
        assert_eq!((l.ipados_used_gb, l.ipados_kept_gb(), l.max_omarchy_gb()), (13, 14, 16));
        assert!(s.layout.apfs_bytes_for(16).is_ok());
    }

    #[test]
    fn a_snapshot_ios_runs_from_is_reported_but_not_removable() {
        let mut raw = j71_ios12();
        raw["layout"]["systemSnapshot"]["removable"] = json!(false);
        raw["layout"]["systemSnapshot"]["mountedAsSystem"] = json!(true);
        let l = parse(raw).layout.flow_layout();
        let snap = l.snapshot.clone().unwrap();
        assert!(snap.runs_from && !snap.removable);
        assert_eq!(l.max_omarchy_gb_without_snapshot(), Some(17), "after the restart without it");
    }

    #[test]
    fn a_split_names_all_partitions_after_apfs() {
        let mut raw = snapshot();
        // APFS shrunk to 5,000,000 blocks, then boot and root partitions after it.
        raw["layout"]["partitions"][1]["lastLBA"] = json!(4_999_999);
        raw["layout"]["partitions"].as_array_mut().unwrap().extend([
            json!({"id": "C", "name": "boot", "bsdName": "disk0s3", "kind": "linux", "firstLBA": 5_000_000, "lastLBA": 5_249_999, "typeGUID": "x", "contents": "x"}),
            json!({"id": "D", "name": "omarchy-a", "bsdName": "disk0s4", "kind": "linux", "firstLBA": 5_250_000, "lastLBA": 7_812_494, "typeGUID": "x", "contents": "x"}),
        ]);
        let s = parse(raw);
        assert_eq!(s.layout.following(), vec!["C".to_string(), "D".to_string()]);
        assert!(parse(snapshot()).layout.following().is_empty());
    }

    #[test]
    fn a_split_leaves_the_chosen_space_and_refuses_too_much() {
        let s = parse(snapshot());
        let bytes = s.layout.apfs_bytes_for(8).unwrap();
        assert_eq!(bytes % 4096, 0);
        assert_eq!((s.layout.splittable_bytes() - bytes) / 1_000_000, 8000);
        assert!(s.layout.apfs_bytes_for(20).is_err());
    }

    #[test]
    fn an_unknown_outcome_keeps_its_reason_and_asks_for_a_restart() {
        let op = |status: &str, message: Option<&str>| Operation {
            id: None,
            status: status.into(),
            message: message.map(Into::into),
            plan: None,
            step_index: None,
            started_at: None,
            observed_at: None,
            observed_capacity_bytes: None,
            apfs_step: None,
        };
        assert_eq!(
            unknown_outcome(&op("unknown", Some("The worker exited."))).as_deref(),
            Some("The worker exited. Restart your iPad, then try again.")
        );
        assert_eq!(unknown_outcome(&op("unknown", None)).as_deref(), Some("The split stopped. Restart your iPad, then try again."));
        assert!(unknown_outcome(&op("stopped", Some("Storage changed."))).is_none());
    }

    #[test]
    fn a_running_shrink_reports_step_released_bytes_and_helper_elapsed_time() {
        let mut raw = snapshot();
        raw["operation"] = json!({
            "id": "op-1",
            "status": "running",
            "stepIndex": 2,
            "startedAt": 1000.0,
            "observedAt": 2500.0,
            "observedCapacityBytes": 238_200_000_000i64,
            "plan": {
                "targetBytes": 131_000_000_000i64,
                "before": { "containerBytes": 256_000_000_000i64 },
                "steps": ["checking", "preparing", "shrinkAPFS", "verifyAPFS", "shrinkPartition", "verifyPartition", "verifyLayout"]
            },
            "apfsStep": {
                "number": 35,
                "plannedCount": 487
            }
        });
        let s = parse(raw);
        let progress = s.operation.as_ref().unwrap().split_progress().unwrap();
        assert_eq!(progress.released_bytes, 17_800_000_000);
        assert_eq!(progress.total_bytes, 125_000_000_000);
        assert_eq!(progress.target_ipados_gb, Some(131));
        assert_eq!(progress.step, Some(35));
        assert_eq!(progress.planned_steps, Some(487));
        assert_eq!(progress.stage, SplitStage::Shrinking);
        assert_eq!(progress.elapsed_secs, Some(1500));
        assert_eq!(progress.rate_elapsed_secs, Some(1500));
        assert_eq!(progress.rate_released_bytes, Some(17_800_000_000));
        assert_eq!(progress.percent(), 14);
        assert_eq!(progress.remaining_minutes(), Some(151));
    }

    #[test]
    fn a_running_shrink_at_target_capacity_or_verify_step_is_finishing() {
        let mut raw = snapshot();
        raw["operation"] = json!({
            "id": "op-1",
            "status": "running",
            "stepIndex": 3,
            "startedAt": 1000.0,
            "observedAt": 4600.0,
            "observedCapacityBytes": 131_000_000_000i64,
            "plan": {
                "targetBytes": 131_000_000_000i64,
                "before": { "containerBytes": 256_000_000_000i64 },
                "steps": ["checking", "preparing", "shrinkAPFS", "verifyAPFS", "shrinkPartition"]
            },
            "apfsStep": { "number": 487, "plannedCount": 487 }
        });
        let p = parse(raw).operation.unwrap().split_progress().unwrap();
        assert!(p.is_finishing());
        assert_eq!(p.percent(), 100);
        assert_eq!(p.remaining_minutes(), None);
    }

    #[test]
    fn partial_null_and_extra_optional_telemetry_never_breaks_terminal_status() {
        for op in [
            json!({"status": "completed"}),
            json!({"status": "completed", "apfsStep": null, "plan": null, "extraField": [1, 2, 3]}),
            json!({"status": "completed", "apfsStep": {"number": 2}, "plan": {"before": {}}}),
            json!({"status": "stopped", "message": "Stopped.", "apfsStep": "unexpected", "plan": {"targetBytes": -1, "before": {"containerBytes": -5}}}),
            json!({"status": "unknown", "message": "Worker exited.", "plan": {"targetBytes": 10, "steps": "not-an-array"}}),
        ] {
            let mut raw = snapshot();
            raw["operation"] = op.clone();
            let s = parse(raw);
            let parsed = s.operation.as_ref().expect("operation parsed");
            assert_eq!(parsed.status, op["status"].as_str().unwrap());
            assert!(parsed.split_progress().is_none());
        }
    }

    #[test]
    fn adopted_split_delivers_all_terminal_outcomes_after_disconnect() {
        let now = Instant::now();
        for (status, expected) in [
            ("completed", SplitOutcome::Completed),
            ("stopped", SplitOutcome::Stopped { why: "Stopped by helper.".into() }),
            ("unknown", SplitOutcome::Stopped { why: "Worker lost. Restart your iPad, then try again.".into() }),
        ] {
            let mut watcher = SplitWatcher::default();
            let mut running = snapshot();
            running["operation"] = json!({
                "id": "op-adopt",
                "status": "running",
                "observedCapacityBytes": 25_000_000_000i64,
                "plan": { "targetBytes": 20_000_000_000i64, "before": { "containerBytes": 30_000_000_000i64 } }
            });
            let running = parse(running);
            watcher.watch("udid-1", running.operation.as_ref().and_then(|o| o.id.clone()));
            assert!(matches!(watcher.handle_snapshot("udid-1", &running, now), SplitOutcome::StillRunning { progress: Some(_) }));
            assert!(watcher.is_watching("udid-1"));

            // Reconnect after disconnect: terminal status is processed immediately.
            let mut ended = snapshot();
            ended["operation"] = json!({
                "id": "op-adopt",
                "status": status,
                "message": if status == "stopped" { "Stopped by helper." } else { "Worker lost." }
            });
            let ended = parse(ended);
            assert_eq!(watcher.handle_snapshot("udid-1", &ended, now + Duration::from_secs(60)), expected);
            assert!(!watcher.is_watching("udid-1"));
        }
    }

    #[test]
    fn reopened_split_without_helper_timestamps_uses_delta_rate_not_lifetime_bytes() {
        let mut watcher = SplitWatcher::default();
        watcher.watch("udid-1", Some("op-no-ts".into()));
        let t0 = Instant::now();
        let make = |obs: i64| {
            let mut raw = snapshot();
            raw["operation"] = json!({
                "id": "op-no-ts",
                "status": "running",
                "observedCapacityBytes": obs,
                "plan": { "targetBytes": 100_000_000_000i64, "before": { "containerBytes": 200_000_000_000i64 } }
            });
            parse(raw)
        };
        // First sample on reopen: already 50 GB shrunk -> no ETA yet (avoid dividing 50 GB by 30 s!).
        let first = watcher.handle_snapshot("udid-1", &make(150_000_000_000), t0);
        match first {
            SplitOutcome::StillRunning { progress: Some(p) } => {
                assert_eq!(p.percent(), 50);
                assert_eq!(p.remaining_minutes(), None);
            }
            other => panic!("expected StillRunning, got {other:?}"),
        }
        // Two minutes later, 2 GB more shrunk -> rate is 1 GB/min -> 48 GB left => 48 min left.
        let next = watcher.handle_snapshot("udid-1", &make(148_000_000_000), t0 + Duration::from_secs(120));
        match next {
            SplitOutcome::StillRunning { progress: Some(p) } => {
                assert_eq!(p.percent(), 52);
                assert_eq!(p.remaining_minutes(), Some(48));
            }
            other => panic!("expected StillRunning, got {other:?}"),
        }
    }

    #[test]
    fn a_shrunk_apfs_in_its_old_partition_is_not_split_yet() {
        let mut raw = snapshot();
        // APFS shrunk to 4,000,000 blocks; its partition still reaches the end.
        raw["layout"]["containerBytes"] = json!(4_000_000i64 * 4096 - 97_656 * 4096);
        let s = parse(raw.clone());
        let bytes = s.layout.container_bytes;
        assert!(!s.layout.split_as(bytes), "the partition still has to shrink");
        // Flow layout preserves exact container bytes so growing back above
        // container_bytes is classified as Grow, not Shrink.
        let flow = s.layout.flow_layout();
        assert_eq!(flow.ipados_container_bytes, bytes as u64);
        assert_eq!(orchard_flow::split_action(&flow, 8), orchard_flow::SplitAction::Grow);
        // Both shrunk: done.
        raw["layout"]["partitions"][1]["lastLBA"] = json!(3_999_999);
        assert!(parse(raw).layout.split_as(bytes));
    }
}
