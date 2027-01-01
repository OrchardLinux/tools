//! Talks to the companion's helper on an iPad running iPadOS with the
//! companion overlay (companion/PROTOCOL.md), through usbmux. Reports the
//! storage layout and the split's progress to the flow as events.
use crate::usbmux;
use orchard_boards::install_plan;
use orchard_cache::{Code, Error, Result};
use orchard_flow::agreed::SplitApproval;
use orchard_flow::{Device, Event, HeldSnapshot, Layout, Partition, SplitProgress};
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
#[derive(Debug, Clone, PartialEq)]
pub struct Hello {
    pub ecid: Option<String>,
    pub machine: String,
    /// The helper's boot and when it started: a new helper (after a restart,
    /// or the app opened again) is told apart from a reconnect to the same one.
    pub boot: Option<String>,
    pub started: Option<f64>,
    /// The ramdisk program alone: why its folder in RAM takes no files (the
    /// folder and the system's error). Nothing sent to it can be kept then.
    pub ram_error: Option<String>,
    /// The ramdisk program alone: it has the split itself, so nothing more
    /// has to be put beside it.
    pub split: bool,
}

impl Hello {
    /// Who answers: the same helper process gives the same value.
    fn helper(&self) -> Option<(String, u64)> {
        Some((self.boot.clone()?, self.started? as u64))
    }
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
    #[serde(rename = "typeGUID", default)]
    pub type_guid: String,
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
    /// How much it raises APFS's minimum, as resize-apfs estimates it. For
    /// the run log only: the split screens don't use it.
    #[serde(default)]
    pub held_bytes: Option<i64>,
    /// The blocks only this snapshot uses (none of iPadOS's live files
    /// shares them), as resize-apfs's engine counted them: at least what its
    /// removal frees. Absent where the engine couldn't count them.
    #[serde(default)]
    pub exclusive_bytes: Option<i64>,
    #[serde(default)]
    pub mounted_as_system: Option<bool>,
    /// Why it can't be removed, where it can't.
    #[serde(default)]
    pub reason: Option<String>,
}

/// resize-apfs's `Operation`, the parts the installer uses. Its dates are
/// seconds since 2001 on the device's clock (Swift's default).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
    /// The plan it carries out.
    #[serde(default)]
    pub plan: Option<OperationPlan>,
    /// The container's size as last measured; it changes only after a step
    /// APFS confirmed.
    #[serde(default)]
    pub observed_capacity_bytes: Option<i64>,
    #[serde(default)]
    pub started_at: Option<f64>,
    #[serde(default)]
    pub last_confirmed_at: Option<f64>,
    /// When the current step started.
    #[serde(default)]
    pub step_started_at: Option<f64>,
    /// The shrink step running (or run last).
    #[serde(default)]
    pub apfs_step: Option<ApfsStep>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationPlan {
    pub target_bytes: i64,
    /// The layout it started from (only the container's size is read).
    #[serde(default)]
    pub before: Option<PlanBefore>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanBefore {
    pub container_bytes: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApfsStep {
    pub target_bytes: i64,
    /// The size the step started from: what it moves is the difference.
    #[serde(default)]
    pub from_bytes: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub layout: StorageLayout,
    pub operation: Option<Operation>,
    /// When the engine took it, on the device's clock.
    #[serde(default)]
    pub captured_at: Option<f64>,
}

/// Swift's reference date (2001-01-01) in Unix seconds.
const REFERENCE_DATE: f64 = 978_307_200.;

impl Snapshot {
    /// How far a running shrink has got, with the engine's times put on
    /// this computer's clock (NOW, Unix seconds) through the snapshot's own
    /// time, so the two clocks needn't agree. None for anything but a
    /// running shrink whose sizes the record names.
    pub fn progress(&self, now: f64) -> Option<SplitProgress> {
        let op = self.operation.as_ref().filter(|o| o.status == "running")?;
        let plan = op.plan.as_ref()?;
        let before = plan.before.as_ref()?.container_bytes;
        if plan.target_bytes <= 0 || before <= plan.target_bytes {
            return None;
        }
        let bytes = |b: i64| b.max(0) as u64;
        // The device's "now": the snapshot's time, else this clock's.
        let device_now = self.captured_at.unwrap_or(now - REFERENCE_DATE);
        let here = |t: Option<f64>| t.filter(|t| t.is_finite()).map(|t| (now - (device_now - t).max(0.)).max(0.) as u64);
        Some(SplitProgress {
            before_bytes: bytes(before),
            target_bytes: bytes(plan.target_bytes),
            measured_bytes: bytes(op.observed_capacity_bytes.unwrap_or(before)),
            step_target_bytes: op.apfs_step.as_ref().map(|s| bytes(s.target_bytes)),
            step_from_bytes: op.apfs_step.as_ref().and_then(|s| s.from_bytes).map(bytes),
            confirmed_at: here(op.last_confirmed_at),
            started_at: here(op.started_at),
            step_started_at: here(op.step_started_at),
        })
    }
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0., |d| d.as_secs_f64())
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
                "{} (present {}, removable {}, holds {:?} bytes, only it uses {:?} bytes, iPadOS runs from it {:?}, reason {:?})",
                s.name, s.present, s.removable, s.held_bytes, s.exclusive_bytes, s.mounted_as_system, s.reason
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

    /// The Linux partitions right after APFS, in disk order, and the last
    /// sector the split may use: up to the first partition after APFS of any
    /// other kind (tvOS's recovery container), else the end of the disk
    /// (`install_plan::split_run`).
    fn split_run(&self) -> (Vec<&StoragePartition>, i64) {
        let apfs = self.apfs().unwrap();
        let kinds: Vec<(u64, &str)> = self
            .partitions
            .iter()
            .map(|p| (p.first_lba.max(0) as u64, if p.kind == "linux" { install_plan::LINUX_DATA } else { p.type_guid.as_str() }))
            .collect();
        let (run, last) = install_plan::split_run(apfs.last_lba.max(0) as u64, self.last_usable_lba.max(0) as u64, &kinds);
        (run.into_iter().map(|i| &self.partitions[i]).collect(), last as i64)
    }

    /// Bytes from the start of iPadOS's container to the end of the space a
    /// split shares out (`split_run`): what is split between iPadOS and
    /// Omarchy A. The companion's helper counts the same (SplitCopy).
    pub fn splittable_bytes(&self) -> i64 {
        let apfs = self.apfs().unwrap();
        (self.split_run().1 - apfs.first_lba + 1) * self.sector_size
    }

    /// The flow's view: iPadOS uses what APFS has allocated, and keeps at
    /// least what APFS reports as its smallest size; everything after it
    /// becomes Omarchy A's. A system snapshot the companion reports present
    /// is always passed on, with only the figures the engine measured: the
    /// space only it uses (rounded down, as "at least"), never a minimum
    /// without it, which APFS reports once it is gone.
    pub fn flow_layout(&self) -> Layout {
        let gb = |b: i64| (b.max(0) as f64 / 1e9).round() as u32;
        let up = |b: i64| (b.max(0) as f64 / 1e9).ceil() as u32;
        let down = |b: i64| (b.max(0) as f64 / 1e9).floor() as u32;
        let apfs = self.apfs().unwrap();
        let floor = self.allocated_bytes.max(self.minimum_container_bytes.unwrap_or(0));
        let snapshot = self.system_snapshot.as_ref().filter(|s| s.present).map(|s| HeldSnapshot {
            name: s.name.clone(),
            frees_gb: s.exclusive_bytes.map(down).filter(|&gb| gb > 0),
            removable: s.removable,
            runs_from: s.mounted_as_system == Some(true),
            reason: s.reason.clone().filter(|r| !r.trim().is_empty()),
        });
        let (behind, last) = self.split_run();
        let outside = behind
            .into_iter()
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
            exact: Some(orchard_flow::Exact {
                total: self.splittable_bytes().max(0) as u64,
                ipados: ((apfs.last_lba - apfs.first_lba + 1) * self.sector_size).max(0) as u64,
                used: self.allocated_bytes.max(0) as u64,
                floor: floor.max(0) as u64,
            }),
            snapshot,
            outside,
            goes: None, outside_bytes: (self.splittable_bytes() - (apfs.last_lba - apfs.first_lba + 1) * self.sector_size).max(0) as u64,
            stays: self.partitions.iter().filter(|p| p.first_lba > last).map(|p| (p.name.clone(), ((p.last_lba - p.first_lba + 1) * self.sector_size).max(0) as u64)).collect(),
        }
    }

    /// The Linux partitions right after APFS: the split removes them all
    /// (the user approved erasing them), leaving iPadOS and free space after
    /// it. Any other partition after APFS stays.
    pub fn following(&self) -> Vec<String> {
        self.split_run().0.into_iter().map(|p| p.id.clone()).collect()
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
        self.apfs_bytes(self.splittable_bytes() - i64::from(omarchy_gb) * 1_000_000_000)
    }

    /// The container size of `bytes`: refused below what iPadOS needs, no
    /// more than there is, in whole blocks.
    pub fn apfs_bytes(&self, bytes: i64) -> Result<i64> {
        let bytes = bytes.min(self.splittable_bytes());
        let floor = self.allocated_bytes.max(self.minimum_container_bytes.unwrap_or(0));
        if bytes < floor {
            return Err(Error::new(Code::InvalidInput, "iPadOS can't give up that much space"));
        }
        // Whole APFS blocks, on a disk with smaller sectors too.
        let unit = self.sector_size.max(4096);
        Ok(bytes / unit * unit)
    }
}

impl Client {
    /// Connects to the helper of the device with this UDID and proves the
    /// overlay's token.
    pub fn connect(socket: &Path, udid: &str, token: &str) -> Result<(Client, Hello)> {
        Client::connect_port(socket, udid, PORT, token)
    }

    /// The same protocol on another port: the program in Apple's restore
    /// ramdisk (orchard_boards::ramdisk::PROBE_PORT).
    pub fn connect_port(socket: &Path, udid: &str, port: u16, token: &str) -> Result<(Client, Hello)> {
        let stream = usbmux::connect(socket, udid, port)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut client = Client { reader: BufReader::new(stream.try_clone()?), stream };
        let hello = client.request(json!({"hello": {"token": token, "protocol": PROTOCOL}}))?;
        if hello["protocol"].as_u64() != Some(PROTOCOL) {
            return Err(fail("the companion speaks another protocol version"));
        }
        let ecid = hello["ecid"].as_str().map(crate::ecid_key);
        let machine = hello["machine"].as_str().unwrap_or_default().to_owned();
        let boot = hello["boot"].as_str().map(str::to_owned);
        let started = hello["started"].as_f64();
        let ram_error = hello["ramError"].as_str().map(str::to_owned);
        let split = hello["split"].as_bool().unwrap_or(false);
        Ok((client, Hello { ecid, machine, boot, started, ram_error, split }))
    }

    /// How long an answer may take: the ramdisk program's first snapshot
    /// starts the Secure Enclave and mounts every volume.
    pub fn answer_within(&mut self, most: Duration) -> Result<()> {
        self.stream.set_read_timeout(Some(most))?;
        Ok(())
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

    /// Any request, its `ok` value (the ramdisk program's exec, put and get).
    pub fn call(&mut self, body: Value) -> Result<Value> {
        self.request(body)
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
        let mut snapshot = Snapshot::parse(raw)?;
        // For a test of what APFS itself does when it is asked for less than
        // the minimum it reports (n56 on iOS 12.5.8: 126.3 of 128 GB with
        // 7 GB in use): the minimum is said and then left out.
        if below_minimum() {
            if let Some(minimum) = snapshot.layout.minimum_container_bytes.take() {
                orchard_cache::note!("companion: APFS reports a minimum of {minimum} bytes; ORCHARD_RAMDISK_BELOW_MINIMUM leaves it out");
            }
        }
        Ok(snapshot)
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

    pub fn split(&mut self, apfs_bytes: i64, revision: &str, replacing: &[String]) -> Result<()> {
        let mut body = json!({"apfs_bytes": apfs_bytes, "revision": revision});
        if below_minimum() {
            body["below_minimum"] = json!(true);
        }
        if !replacing.is_empty() {
            body["replacing"] = json!(replacing);
        }
        self.request(json!({ "split": body })).map(drop)
    }
}

pub enum Job {
    /// The device runs iPadOS: connect to its companion.
    /// `port` is the companion's own ([`PORT`]), or the one our program in
    /// Apple's restore ramdisk answers on.
    Attach { udid: String, device: Device, token: String, port: u16 },
    /// Split, leaving `omarchy_gb` for Omarchy A.
    Split { omarchy_gb: u32 },
    /// Split, giving iPadOS `ipados` bytes.
    Resize { ipados: u64 },
    /// Continue a split a restart interrupted, at exactly this container
    /// size, on the storage it was approved on (`splittable_bytes`).
    ContinueSplit { apfs_bytes: u64, splittable_bytes: u64 },
    /// Read the storage again and report it.
    Refresh,
    /// Remove the system snapshot of this name, then report the storage.
    RemoveSnapshot { name: String },
    /// Rename the system snapshot iPadOS runs from; the iPad restarts.
    RenameSnapshot { name: String },
    /// Restart the iPad; answers when the companion took the request (or not).
    Restart(Sender<bool>),
    /// What the flow confirmed for the storage (`Flow::split_approval`):
    /// the device, and the layout a split or a snapshot's removal was
    /// confirmed on. A job that changes the storage is refused where the
    /// device connected or the layout held here is another ([`confirmed`]).
    Approved(Option<SplitApproval>),
}

/// What a refused job says.
pub const NOT_CONFIRMED: &str = "The storage isn't the one that was confirmed. Nothing was changed. Choose the split again.";

/// Whether a job that changes the storage may go to `device` with the
/// layout held here (`layout`; None: a job bound to the device alone, as
/// continuing a split, which names the storage's size itself): only as
/// confirmed for this device, on exactly this layout.
fn confirmed(approved: Option<&SplitApproval>, device: Option<&orchard_flow::DeviceId>, layout: Option<&orchard_flow::Layout>) -> bool {
    match (approved, device) {
        (Some(approved), Some(device)) => approved.device == *device && layout.is_none_or(|held| approved.layout.as_ref() == Some(held)),
        _ => false,
    }
}

/// What the helper said, as the flow hears it: with the device it is on,
/// so that another unit's helper counts for nothing in a run.
fn named(target: &Option<Target>, event: Event) -> Event {
    match target {
        Some(target) => Event::Of(target.device.id.clone(), Box::new(event)),
        None => event,
    }
}

/// A layout as the flow hears it: with the device it is of.
fn read_by(target: &Option<Target>, layout: orchard_flow::Layout) -> Event {
    let device = target.as_ref().map(|t| t.device.id.clone()).unwrap_or_else(|| orchard_flow::DeviceId(String::new()));
    Event::IpadosRead { device, layout }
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
    port: u16,
}

/// A live connection and what it knows.
struct Session {
    client: Client,
    layout: StorageLayout,
    splitting: bool,
}

/// How often a lost or not yet started companion is tried again.
const RETRY: Duration = Duration::from_secs(2);

/// How long an "unknown" outcome right after connecting waits for the
/// helper's first inspection.
const UNKNOWN_GRACE: Duration = Duration::from_secs(12);

/// How long the helper may answer that it cannot read the storage before
/// the run stops with its words: a disk it can't make sense of stays so
/// (orchard#892, where the installer otherwise waited for good).
const REFUSING: Duration = Duration::from_secs(60);

/// How often the helper's log is copied while connected.
const LOG_EVERY: Duration = Duration::from_secs(30);

/// Why a split whose outcome the iPad couldn't confirm ended, and what clears
/// it: the iPad refuses every new split until it restarts. Kept for every later
/// refusal, which would otherwise only say that an outcome is unknown.
fn unknown_outcome(op: &Operation) -> Option<String> {
    (op.status == "unknown").then(|| {
        let why = op.message.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("The split stopped.");
        format!("{why} {RESTART_AND_RETRY}")
    })
}

/// What a split whose outcome is unknown asks for.
const RESTART_AND_RETRY: &str = "Restart your iPad, then try again.";

/// The test switch that asks APFS for sizes below the minimum it reports.
fn below_minimum() -> bool {
    std::env::var_os("ORCHARD_RAMDISK_BELOW_MINIMUM").is_some()
}

/// Where the helper's log of the device goes: `companion-<board>-<udid>.log`
/// in `logs`, the board first, so the logs of several devices are told
/// apart by name; `companion-<udid>.log` where the board is not known.
pub fn log_file(logs: &Path, board: &str, udid: &str) -> std::path::PathBuf {
    let short: String = udid.chars().take(12).collect();
    match board.is_empty() {
        true => logs.join(format!("companion-{short}.log")),
        false => logs.join(format!("companion-{board}-{short}.log")),
    }
}

/// Copies the helper's log to [`log_file`] (best effort).
fn save_log(client: &mut Client, logs: &Path, board: &str, udid: &str) -> Option<String> {
    match client.log() {
        Ok(text) => {
            let _ = std::fs::create_dir_all(logs);
            let _ = std::fs::write(log_file(logs, board, udid), &text);
            Some(text)
        }
        Err(e) => {
            orchard_cache::note!("companion: log: {e}");
            None
        }
    }
}

/// The last `most` lines of a log.
fn last_lines(text: &str, most: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(most)..].to_vec()
}

fn run(jobs: Receiver<Job>, events: Sender<Event>, logs: std::path::PathBuf) {
    let socket = Path::new(usbmux::SOCKET);
    let mut target: Option<Target> = None;
    let mut approved: Option<SplitApproval> = None;
    let mut session: Option<Session> = None;
    // Whether the flow has this target's layout (later connections are
    // reconnects), and when to try connecting next.
    let mut announced = false;
    // A split this run started and hasn't seen end: watched again after a
    // reconnect, which may find it already done (the connection can drop
    // while the iPad works).
    let mut split_pending = false;
    // A snapshot removal whose answer didn't come (the connection dropped or
    // timed out): the layout is reported again after the reconnect.
    let mut layout_pending = false;
    let mut next_try = Instant::now();
    let mut last_error = String::new();
    // Since when the helper has answered without a layout.
    let mut refusing: Option<Instant> = None;
    let (mut last_ping, mut last_poll) = (Instant::now(), Instant::now());
    let mut last_log = Instant::now();
    // The helper that answered last (its boot and start), and when.
    let mut last_helper: Option<(String, u64)> = None;
    let mut connected_at = Instant::now();
    loop {
        let job = match jobs.recv_timeout(Duration::from_millis(250)) {
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match job {
            Some(Job::Attach { udid, device, token, port }) => {
                // The same iPad again (USB noticed it twice): keep the connection.
                let same = target.as_ref().is_some_and(|t| t.udid == udid && t.token == token);
                if !(same && session.is_some()) {
                    if !same {
                        announced = false;
                    }
                    target = Some(Target { udid, device, token, port });
                    session = None;
                    next_try = Instant::now();
                }
            }
            Some(Job::Approved(now)) => approved = now,
            Some(job @ (Job::Split { .. } | Job::Resize { .. })) => {
                let device = target.as_ref().map(|t| t.device.id.clone());
                let result = session.as_mut().ok_or_else(|| fail("the companion is not connected")).and_then(|s| {
                    // What goes after iPadOS is what this layout lists: only
                    // the layout that was confirmed, on the device it was
                    // confirmed for.
                    if !confirmed(approved.as_ref(), device.as_ref(), Some(&s.layout.flow_layout())) {
                        return Err(Error::new(Code::InvalidInput, NOT_CONFIRMED));
                    }
                    let bytes = match job {
                        Job::Split { omarchy_gb } => s.layout.apfs_bytes_for(omarchy_gb)?,
                        Job::Resize { ipados } => s.layout.apfs_bytes(ipados as i64)?,
                        _ => unreachable!("matched above"),
                    };
                    let replacing = s.layout.following();
                    // Already split exactly so (only free space after APFS, the
                    // same size, e.g. after an accidental close): nothing to do.
                    if s.layout.split_as(bytes) {
                        let _ = events.send(named(&target, Event::SplitUnchanged));
                        let _ = events.send(named(&target, Event::SplitFinished { ok: true }));
                        return Ok(());
                    }
                    s.client.split(bytes, &s.layout.revision, &replacing)?;
                    s.splitting = true;
                    split_pending = true;
                    last_poll = Instant::now();
                    Ok(())
                });
                if let Err(e) = result {
                    split_pending = false;
                    orchard_cache::note!("companion: split: {e}");
                    let fresh = session.as_mut().and_then(|s| s.client.snapshot().ok());
                    let why = fresh.as_ref().and_then(|f| f.operation.as_ref()).and_then(unknown_outcome).unwrap_or_else(|| e.to_string());
                    let _ = events.send(named(&target, Event::SplitRefused(why)));
                    if let (Some(s), Some(fresh)) = (session.as_mut(), fresh) {
                        s.layout = fresh.layout;
                        let _ = events.send(named(&target, read_by(&target, s.layout.flow_layout())));
                    }
                }
            }
            Some(Job::ContinueSplit { apfs_bytes, splittable_bytes }) => {
                let device = target.as_ref().map(|t| t.device.id.clone());
                let result = session.as_mut().ok_or_else(|| fail("the companion is not connected")).and_then(|s| {
                    if !confirmed(approved.as_ref(), device.as_ref(), None) {
                        return Err(Error::new(Code::InvalidInput, NOT_CONFIRMED));
                    }
                    let fresh = s.client.snapshot()?;
                    s.layout = fresh.layout.clone();
                    let bytes = apfs_bytes as i64;
                    // The engine's word on the interruption, where it has one.
                    let why = fresh.operation.as_ref().and_then(|o| o.message.clone());
                    let changed = |what: &str| {
                        let base = why.clone().map_or_else(String::new, |w| format!("{w} "));
                        Error::new(Code::InvalidInput, format!("{base}{what} Choose the split again."))
                    };
                    if fresh.layout.splittable_bytes() != splittable_bytes as i64 {
                        return Err(changed("The storage isn't the one the split was approved on."));
                    }
                    let floor = fresh.layout.allocated_bytes.max(fresh.layout.minimum_container_bytes.unwrap_or(0));
                    if bytes < floor || bytes % fresh.layout.sector_size != 0 {
                        return Err(changed("iPadOS can no longer shrink to the approved size."));
                    }
                    if s.layout.split_as(bytes) {
                        let _ = events.send(named(&target, Event::SplitUnchanged));
                        let _ = events.send(named(&target, Event::SplitFinished { ok: true }));
                        return Ok(());
                    }
                    orchard_cache::note!("companion: continuing the split at {bytes} bytes for iPadOS");
                    let replacing = s.layout.following();
                    s.client.split(bytes, &s.layout.revision, &replacing)?;
                    s.splitting = true;
                    split_pending = true;
                    last_poll = Instant::now();
                    Ok(())
                });
                if let Err(e) = result {
                    split_pending = false;
                    orchard_cache::note!("companion: continue split: {e}");
                    let fresh = session.as_mut().and_then(|s| s.client.snapshot().ok());
                    let why = fresh.as_ref().and_then(|f| f.operation.as_ref()).and_then(unknown_outcome).unwrap_or_else(|| e.to_string());
                    let _ = events.send(named(&target, Event::SplitRefused(why)));
                    if let (Some(s), Some(fresh)) = (session.as_mut(), fresh) {
                        s.layout = fresh.layout;
                        let _ = events.send(named(&target, read_by(&target, s.layout.flow_layout())));
                    }
                }
            }
            Some(Job::Restart(done)) => {
                let ok = session.as_mut().is_some_and(|s| s.client.restart().map_err(|e| orchard_cache::note!("companion: restart: {e}")).is_ok());
                let _ = done.send(ok);
            }
            Some(Job::RemoveSnapshot { name }) => match session.as_mut() {
                None => {
                    let _ = events.send(named(&target, Event::SnapshotRefused("The installer lost the connection to your iPad. Try again.".into())));
                }
                Some(s) if !confirmed(approved.as_ref(), target.as_ref().map(|t| &t.device.id), Some(&s.layout.flow_layout())) => {
                    let _ = events.send(named(&target, Event::SnapshotRefused(NOT_CONFIRMED.into())));
                }
                Some(s) => {
                    let revision = s.layout.revision.clone();
                    match s.client.remove_snapshot(&name, &revision) {
                        Ok(fresh) => {
                            orchard_cache::note!("companion: removed snapshot {name}; {}", fresh.layout.describe());
                            s.layout = fresh.layout;
                            let _ = events.send(named(&target, read_by(&target, s.layout.flow_layout())));
                        }
                        // The helper's answer: it didn't remove it.
                        Err(e) if e.code == Code::InvalidInput => {
                            orchard_cache::note!("companion: remove snapshot: {e}");
                            let _ = events.send(named(&target, Event::SnapshotRefused(e.to_string())));
                        }
                        // No answer: it may have been removed all the same.
                        // Read the storage again once reconnected.
                        Err(e) => {
                            orchard_cache::note!("companion: remove snapshot: {e}; reading the storage again");
                            session = None;
                            layout_pending = true;
                            next_try = Instant::now() + RETRY;
                            let _ = events.send(named(&target, Event::CompanionLost));
                        }
                    }
                }
            },
            Some(Job::RenameSnapshot { name }) => match session.as_mut() {
                None => {
                    let _ = events.send(named(&target, Event::SnapshotRefused("The installer lost the connection to your iPad. Try again.".into())));
                }
                Some(s) if !confirmed(approved.as_ref(), target.as_ref().map(|t| &t.device.id), Some(&s.layout.flow_layout())) => {
                    let _ = events.send(named(&target, Event::SnapshotRefused(NOT_CONFIRMED.into())));
                }
                Some(s) => {
                    let revision = s.layout.revision.clone();
                    match s.client.rename_snapshot(&name, &revision) {
                        // Renamed; the iPad restarts in a moment and the
                        // companion goes with it.
                        Ok(()) => {
                            orchard_cache::note!("companion: renamed snapshot {name}; the iPad restarts");
                            session = None;
                            next_try = Instant::now() + RETRY;
                            let _ = events.send(named(&target, Event::SnapshotRenamed));
                        }
                        Err(e) if e.code == Code::InvalidInput => {
                            orchard_cache::note!("companion: rename snapshot: {e}");
                            let _ = events.send(named(&target, Event::SnapshotRefused(e.to_string())));
                        }
                        // No answer: it may have been renamed and the iPad be
                        // restarting. The round into DFU mode follows either
                        // way; the next layout says what is left.
                        Err(e) => {
                            orchard_cache::note!("companion: rename snapshot: {e}; going on with the restart");
                            session = None;
                            next_try = Instant::now() + RETRY;
                            let _ = events.send(named(&target, Event::SnapshotRenamed));
                        }
                    }
                }
            },
            Some(Job::Refresh) => match session.as_mut().map(|s| s.client.snapshot().map(|f| (f, s))) {
                Some(Ok((fresh, s))) => {
                    s.layout = fresh.layout;
                    let _ = events.send(named(&target, read_by(&target, s.layout.flow_layout())));
                }
                // Not answering: as a lost connection (Reconnecting…, then again).
                Some(Err(e)) => {
                    orchard_cache::note!("companion: refresh: {e}");
                    session = None;
                    next_try = Instant::now();
                    let _ = events.send(named(&target, Event::CompanionLost));
                }
                None => {
                    orchard_cache::note!("companion: refresh: not connected");
                    let _ = events.send(named(&target, Event::CompanionLost));
                }
            },
            None => {}
        }
        // Connect, or reconnect after a drop, while there is an iPad to reach.
        if session.is_none() && Instant::now() >= next_try {
            if let Some(t) = &target {
                next_try = Instant::now() + RETRY;
                match open(socket, t) {
                    Ok(Opened::Ready(mut client, snapshot, helper)) => {
                        // Another helper than the one announced (the iPad restarted
                        // and the helper started again, or its app was opened
                        // again): its layout is news, as on the first connection.
                        // Without this a second helper in one run got no layout and
                        // the screen waiting for it gave up (the make-room map, 2.11).
                        if helper.is_some() && helper != last_helper {
                            if last_helper.is_some() {
                                orchard_cache::note!("companion: a new helper answers; its layout goes to the flow");
                            }
                            announced = false;
                            // The split the earlier helper ran is told by the iPad's
                            // copy of its record (split_check), not by this one's
                            // first answer: the flow continues it from there.
                            if last_helper.is_some() {
                                split_pending = false;
                            }
                            last_helper = helper.clone();
                        }
                        connected_at = Instant::now();
                        let _ = save_log(&mut client, &logs, &t.device.board, &t.udid);
                        last_log = Instant::now();
                        let running = snapshot.operation.as_ref().filter(|o| o.status == "running");
                        let splitting = running.is_some() || split_pending;
                        if announced {
                            let _ = events.send(named(&target, Event::CompanionBack));
                            if std::mem::take(&mut layout_pending) {
                                let _ = events.send(named(&target, read_by(&target, snapshot.layout.flow_layout())));
                            } else if !splitting {
                                // The layout held here from now on is this
                                // reading: the flow has to have it too, or
                                // what it confirms is another layout than
                                // the one a job is checked against.
                                let _ = events.send(named(&target, Event::LayoutRefreshed { device: t.device.id.clone(), layout: snapshot.layout.flow_layout() }));
                            }
                        } else if let Some(op) = running {
                            // A split this run didn't start is running (the
                            // installer was closed during it): watch it again.
                            let target = op.plan.as_ref().map_or(0, |p| p.target_bytes);
                            let omarchy_gb = ((snapshot.layout.splittable_bytes() - target).max(0) as f64 / 1e9).round() as u32;
                            // (It names its device itself.)
                            let _ = events.send(Event::SplitRunning { device: t.device.clone(), omarchy_gb });
                            announced = true;
                        } else {
                            let _ = events.send(named(&target, read_by(&target, snapshot.layout.flow_layout())));
                            announced = true;
                        }
                        if splitting {
                            if let Some(progress) = snapshot.progress(unix_now()) {
                                let _ = events.send(named(&target, Event::SplitProgress(progress)));
                            }
                        }
                        session = Some(Session { client, layout: snapshot.layout.clone(), splitting });
                        // A split of ours: its state now, not in POLL.
                        last_poll = if split_pending { Instant::now() - POLL } else { Instant::now() };
                        last_ping = Instant::now();
                        last_error.clear();
                        refusing = None;
                    }
                    // Not listening yet (still booting) or not reachable: try again.
                    Ok(Opened::NotYet(e)) => {
                        if e != last_error {
                            orchard_cache::note!("companion: waiting: {e}");
                            last_error = e;
                        }
                    }
                    // The helper answers but has no layout: it may still be
                    // starting; the same for a minute, and that is its answer.
                    Ok(Opened::NoLayout(e)) => {
                        if e != last_error {
                            orchard_cache::note!("companion: waiting: {e}");
                            last_error = e.clone();
                        }
                        if refusing.get_or_insert_with(Instant::now).elapsed() >= REFUSING {
                            orchard_cache::note!("companion: the helper can't read the storage: {e}");
                            let _ = events.send(named(&target, Event::ChainFailed(e)));
                            target = None;
                            refusing = None;
                        }
                    }
                    // Answers, but can't be used: the flow says so.
                    Ok(Opened::Refused(e)) => {
                        orchard_cache::note!("companion: {e}");
                        let _ = events.send(named(&target, Event::ChainFailed(e)));
                        target = None;
                    }
                    Err(e) => orchard_cache::note!("companion: {e}"),
                }
            }
        }
        let Some(s) = session.as_mut() else { continue };
        let result = (|| -> Result<()> {
            if last_ping.elapsed() >= PING {
                s.client.ping()?;
                last_ping = Instant::now();
            }
            // While the storage is resized the log is copied every second:
            // a device that drops off USB then leaves its last lines here,
            // not only what it said up to 30 s before (an iPhone 8 was gone
            // 6 s into a resize, 2026-12-21, and the copy held nothing of it).
            if last_log.elapsed() >= if s.splitting { Duration::from_secs(1) } else { LOG_EVERY } {
                last_log = Instant::now();
                if let Some(t) = &target {
                    let _ = save_log(&mut s.client, &logs, &t.device.board, &t.udid);
                }
            }
            if s.splitting && last_poll.elapsed() >= POLL {
                last_poll = Instant::now();
                let snapshot = s.client.snapshot()?;
                match snapshot.operation.as_ref().map(|o| o.status.as_str()) {
                    Some("completed") => {
                        s.splitting = false;
                        split_pending = false;
                        s.layout = snapshot.layout;
                        let _ = events.send(named(&target, Event::SplitFinished { ok: true }));
                    }
                    // An older helper answers "unknown" until its first inspection
                    // after a restart turns it into the restart's message.
                    Some("unknown") if connected_at.elapsed() < UNKNOWN_GRACE => {}
                    status => {
                        let op = snapshot.operation.as_ref();
                        let progress = snapshot.progress(unix_now());
                        // A step past the bound no real step reaches is stuck: the
                        // split has failed, as one whose outcome is unknown.
                        let stuck = progress.as_ref().and_then(|p| p.stuck(unix_now() as u64)).map(|why| format!("{why} {RESTART_AND_RETRY}"));
                        let why = match (status, stuck) {
                            (_, Some(stuck)) => stuck,
                            (Some("stopped" | "unknown"), None) => {
                                op.and_then(unknown_outcome).or_else(|| op.and_then(|o| o.message.clone())).unwrap_or_else(|| "The split stopped.".into())
                            }
                            (_, None) => {
                                if let Some(progress) = progress {
                                    let _ = events.send(named(&target, Event::SplitProgress(progress)));
                                }
                                return Ok(());
                            }
                        };
                        s.splitting = false;
                        split_pending = false;
                        orchard_cache::note!("companion: split stopped: {why}");
                        // What stopped it is in the helper's log, and the device may
                        // restart next: its copy is taken first.
                        if let Some(t) = &target {
                            if let Some(text) = save_log(&mut s.client, &logs, &t.device.board, &t.udid) {
                                orchard_cache::note!("companion: the device's last lines:");
                                for line in last_lines(&text, 60) {
                                    orchard_cache::note!("  {line}");
                                }
                            }
                            last_log = Instant::now();
                        }
                        let _ = events.send(named(&target, Event::SplitRefused(why)));
                        // The split is chosen again from the layout as it is now.
                        let fresh = s.client.snapshot()?;
                        s.layout = fresh.layout;
                        let _ = events.send(named(&target, read_by(&target, s.layout.flow_layout())));
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            // Reconnect right away; the device may also freeze for a while
            // during the split, which USB tells the flow about.
            orchard_cache::note!("companion: connection lost: {e}");
            session = None;
            next_try = Instant::now();
            let _ = events.send(named(&target, Event::CompanionLost));
        }
    }
}

enum Opened {
    Ready(Client, Box<Snapshot>, Option<(String, u64)>),
    NotYet(String),
    /// The helper answers, but with an error instead of the layout.
    NoLayout(String),
    Refused(String),
}

/// One connection attempt: checks it is the user's device and reads the
/// layout.
fn open(socket: &Path, t: &Target) -> Result<Opened> {
    let (mut client, hello) = match Client::connect_port(socket, &t.udid, t.port, &t.token) {
        Ok(c) => c,
        Err(e) => return Ok(Opened::NotYet(e.to_string())),
    };
    if hello.ecid.as_deref() != Some(t.device.id.0.as_str()) {
        return Ok(Opened::Refused("the iPad running iPadOS is not the device that was in DFU".into()));
    }
    let snapshot = match client.snapshot() {
        Ok(s) => s,
        Err(e) if e.code == Code::InvalidInput => return Ok(Opened::NoLayout(e.to_string())),
        Err(e) => return Ok(Opened::NotYet(e.to_string())),
    };
    orchard_cache::note!("companion: {}", snapshot.layout.describe());
    if let Some(issue) = &snapshot.layout.issue {
        return Ok(Opened::Refused(issue.clone()));
    }
    let helper = hello.helper();
    Ok(Opened::Ready(client, Box::new(snapshot), helper))
}

#[cfg(test)]
mod confirmed_tests {
    use super::*;
    use orchard_flow::{DeviceId, Layout};

    /// A job that changes the storage goes only to the device it was
    /// confirmed for, with the layout it was confirmed on.
    #[test]
    fn a_split_goes_only_as_confirmed() {
        let layout = |ipados_gb| Layout { total_gb: 128, ipados_gb, ipados_used_gb: 41, ipados_floor_gb: 0, exact: None, snapshot: None, outside: vec![], outside_bytes: 0, goes: None, stays: vec![] };
        let (a, b) = (DeviceId("a".into()), DeviceId("b".into()));
        let on = SplitApproval { device: a.clone(), layout: Some(layout(128)) };
        assert!(confirmed(Some(&on), Some(&a), Some(&layout(128))));
        assert!(!confirmed(Some(&on), Some(&b), Some(&layout(128))), "another device is connected");
        assert!(!confirmed(Some(&on), Some(&a), Some(&layout(96))), "its layout is another than was shown");
        assert!(!confirmed(None, Some(&a), Some(&layout(128))), "nothing confirmed");
        assert!(!confirmed(Some(&on), None, Some(&layout(128))), "nothing connected");
        // Continuing a split is bound to the device (and names the size of
        // the storage itself).
        let device_only = SplitApproval { device: a.clone(), layout: None };
        assert!(confirmed(Some(&device_only), Some(&a), None) && !confirmed(Some(&device_only), Some(&b), None));
        assert!(!confirmed(Some(&device_only), Some(&a), Some(&layout(128))), "no layout was confirmed");
        // A layout names its device.
        assert!(matches!(read_by(&None, layout(1)), Event::IpadosRead { device, .. } if device.0.is_empty()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ramdisk_programs_snapshot_reads_as_the_helpers() {
        // ramdisk/orchard-ramdisk's answer for a disk image (one APFS
        // partition), with its own extra "ramdisk" field.
        let raw: Value = serde_json::from_str(r#"{"layout":{"revision":"823934A6-8AA3-C823-2780-134346DE211C","diskID":"C51ED221-5A40-4721-BCD1-E5AA1D30265A","diskName":"disk0","deviceName":"arm64","sectorSize":512,"totalBlocks":131072,"firstUsableLBA":34,"lastUsableLBA":131038,"partitions":[{"id":"0267E554-9761-4483-AAFE-6FA14B074718","name":"disk image","bsdName":"disk0s1","kind":"apfs","firstLBA":40,"lastLBA":131031,"typeGUID":"7C3457EF-0000-11AA-AA11-00306543ECAC","contents":"APFS"}],"containerID":"C8AF96FB-B0C2-44F7-9B5F-39A50D01BC2D","backingPartitionID":"0267E554-9761-4483-AAFE-6FA14B074718","containerBytes":67067904,"allocatedBytes":823296,"minimumContainerBytes":null,"growthSupported":false,"issue":null},"operation":null,"ramdisk":{"sep":"not tried","volumes":"not tried"}}"#).unwrap();
        let mut snapshot: Snapshot = serde_json::from_value(raw.clone()).unwrap();
        snapshot.layout = snapshot.layout.resolve(&raw["layout"]).unwrap();
        assert!(snapshot.operation.is_none());
        assert_eq!(snapshot.layout.splittable_bytes(), (131038 - 40 + 1) * 512);
        assert!(snapshot.layout.following().is_empty());
    }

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
        assert_eq!(l.max_omarchy_gb(), 11);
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
    fn a_reported_snapshot_is_passed_on_with_only_measured_figures() {
        let s = parse(j71_ios12());
        assert_eq!(s.layout.splittable_bytes(), 31_999_946_752);
        let l = s.layout.flow_layout();
        assert_eq!((l.total_gb, l.ipados_used_gb, l.ipados_kept_gb()), (32, 13, 32), "13 GB used, APFS keeps 32");
        assert_eq!(l.max_omarchy_gb(), 0, "no more than APFS can shrink to");
        let snap = l.snapshot.clone().unwrap();
        assert!(snap.removable && !snap.runs_from);
        // heldBytes is no figure the split uses; without the engine's count
        // of what only the snapshot uses, the box names no number.
        assert_eq!(snap.frees_gb, None);
        // The split itself never goes below APFS's minimum while it is there.
        assert!(s.layout.apfs_bytes_for(10).is_err());
        assert!(s.layout.describe().contains("allocated 12638662656 bytes, APFS minimum Some(31711035392) bytes"));
    }

    #[test]
    fn what_only_the_snapshot_uses_is_its_number_rounded_down() {
        let mut raw = j71_ios12();
        raw["layout"]["systemSnapshot"]["exclusiveBytes"] = json!(3_900_000_000u64);
        assert_eq!(parse(raw.clone()).layout.flow_layout().snapshot.unwrap().frees_gb, Some(3), "at least 3 GB, not 4");
        raw["layout"]["systemSnapshot"]["exclusiveBytes"] = json!(400_000_000u64);
        assert_eq!(parse(raw).layout.flow_layout().snapshot.unwrap().frees_gb, None, "under 1 GB names no number");
    }

    /// La_JennyLove's iPad Air (16 GB, 15 GB used, 10 December 2026): APFS's
    /// minimum is the whole container and the companion reports a snapshot
    /// that holds more than the gap between allocated and minimum. It was
    /// hidden as "stale" and the screen pointed to `orchard resize`; now the
    /// snapshot box shows, with the engine's figure.
    fn ipad_air_16gb_full() -> Value {
        let mut raw = snapshot();
        let layout = &mut raw["layout"];
        layout["lastUsableLBA"] = json!(3_906_244);
        layout["partitions"] = json!([
            {"id": "B", "name": "Container", "bsdName": "disk0s1", "kind": "apfs", "firstLBA": 8, "lastLBA": 3_906_244, "typeGUID": "x", "contents": "APFS"}
        ]);
        layout["containerBytes"] = json!(15_999_946_752u64);
        layout["allocatedBytes"] = json!(15_000_000_000u64);
        layout["minimumContainerBytes"] = json!(15_999_946_752u64);
        layout["systemSnapshot"] = json!({
            "name": "orig-fs", "present": true, "removable": true,
            "heldBytes": 6_200_000_000u64, "exclusiveBytes": 2_400_000_000u64
        });
        raw
    }

    #[test]
    fn a_full_16_gb_ipad_with_a_snapshot_gets_the_snapshot_box() {
        let s = parse(ipad_air_16gb_full());
        let l = s.layout.flow_layout();
        assert_eq!((l.total_gb, l.ipados_used_gb, l.ipados_kept_gb(), l.max_omarchy_gb()), (16, 15, 16, 0));
        let snap = l.snapshot.clone().expect("a reported snapshot is never hidden");
        assert_eq!((snap.removable, snap.frees_gb), (true, Some(2)));
        assert_eq!(l.snapshot_offer().map(|(_, o)| o), Some(orchard_flow::SnapshotOffer::Remove));
        assert_eq!(orchard_flow::no_room_hint(&l), None, "the box says it; no CLI pointer");
        assert_eq!(orchard_flow::snapshot_title(&l), "A system snapshot holds at least 2 GB");
    }

    /// The ramdisk program's report (ricktav's iPhone 6 Plus, 128 GB, iOS
    /// 12.5.8, 21 December 2026, tools#399): the restore's snapshot holds
    /// APFS's minimum at nearly the whole container. iOS isn't running, so
    /// it goes at once; the program counts no blocks, so no number is named.
    #[test]
    fn the_ramdisk_reports_the_restores_snapshot_as_removable() {
        let mut raw = snapshot();
        let layout = &mut raw["layout"];
        layout["lastUsableLBA"] = json!(31_249_994);
        layout["partitions"] = json!([
            {"id": "B", "name": "Container", "bsdName": "disk0s1", "kind": "apfs", "firstLBA": 6, "lastLBA": 31_249_994, "typeGUID": "x", "contents": "APFS"}
        ]);
        layout["containerBytes"] = json!(127_999_954_944u64);
        layout["allocatedBytes"] = json!(7_652_753_408u64);
        layout["minimumContainerBytes"] = json!(126_324_047_872u64);
        layout["systemSnapshot"] = json!({"name": "com.apple.os.update-0123", "present": true, "removable": true, "mountedAsSystem": false});
        let l = parse(raw).layout.flow_layout();
        let snap = l.snapshot.clone().expect("reported");
        assert_eq!((snap.name.as_str(), snap.removable, snap.runs_from, snap.frees_gb), ("com.apple.os.update-0123", true, false, None));
        assert_eq!(l.snapshot_offer().map(|(_, o)| o), Some(orchard_flow::SnapshotOffer::Remove));
        assert_eq!(orchard_flow::snapshot_title(&l), "A system snapshot holds space");
    }

    #[test]
    fn after_removal_the_split_uses_the_newly_reported_minimum() {
        // The engine rescans after the removal: the snapshot is gone and APFS
        // reports its new minimum, which the split uses as it is.
        let mut raw = ipad_air_16gb_full();
        raw["layout"]["allocatedBytes"] = json!(12_600_000_000u64);
        raw["layout"]["minimumContainerBytes"] = json!(4_100_000_000u64);
        raw["layout"]["systemSnapshot"] = json!({"name": "orig-fs", "present": false, "removable": false});
        let s = parse(raw);
        let l = s.layout.flow_layout();
        assert!(l.snapshot.is_none());
        assert_eq!((l.ipados_used_gb, l.ipados_kept_gb(), l.max_omarchy_gb()), (13, 13, 2));
        assert!(orchard_flow::no_room_hint(&l).is_some_and(|h| h.starts_with("Delete some apps or files on your")));
    }

    #[test]
    fn a_full_ipad_without_a_snapshot_is_asked_to_free_space() {
        let mut raw = ipad_air_16gb_full();
        raw["layout"]["systemSnapshot"] = Value::Null;
        let l = parse(raw).layout.flow_layout();
        assert!(l.snapshot.is_none());
        let hint = orchard_flow::no_room_hint(&l).unwrap();
        // (The device word follows the device: other tests change it.)
        assert!(hint.starts_with("Delete some apps or files on your") && hint.ends_with(", then check again."), "{hint}");
        assert!(!hint.contains("orchard resize"));
    }

    /// `orchard resize` gives sizes in bytes: the smallest one and the whole
    /// disk to its last block, in whole APFS blocks, and never below what
    /// APFS needs.
    #[test]
    fn a_size_in_bytes_reaches_both_ends() {
        let mut raw = j71_ios12();
        raw["layout"]["minimumContainerBytes"] = json!(12_713_000_960u64);
        raw["layout"]["systemSnapshot"] = Value::Null;
        let s = parse(raw);
        let exact = s.layout.flow_layout().bytes();
        assert_eq!((exact.total as i64, exact.floor), (s.layout.splittable_bytes(), 12_713_000_960));
        let most = s.layout.apfs_bytes(i64::MAX).unwrap();
        assert!(most % 4096 == 0 && s.layout.splittable_bytes() - most < 4096);
        let least = s.layout.apfs_bytes(orchard_flow::smallest_ipados(exact.floor) as i64).unwrap();
        assert!(least % 4096 == 0 && least >= 12_713_000_960 && least <= 13_213_000_960);
        assert!(s.layout.apfs_bytes(12_713_000_959).is_err());
    }

    #[test]
    fn once_the_snapshot_is_gone_the_split_has_room() {
        let mut raw = j71_ios12();
        raw["layout"]["minimumContainerBytes"] = json!(12_713_000_960u64);
        raw["layout"]["systemSnapshot"] = Value::Null;
        let s = parse(raw);
        let l = s.layout.flow_layout();
        assert_eq!((l.ipados_used_gb, l.ipados_kept_gb(), l.max_omarchy_gb()), (13, 13, 18));
        assert!(l.snapshot.is_none());
        assert!(s.layout.apfs_bytes_for(18).is_ok());
    }

    /// Whatever its figures say, a snapshot reported present is shown: the
    /// J71's answer to remove_snapshot (3 December 2026) listed it with 19 GB
    /// under a 13.1 GB minimum. That was the engine answering from a scan
    /// before the removal (fixed there); the installer shows what is reported.
    #[test]
    fn a_reported_snapshot_is_never_hidden_by_its_figures() {
        let mut raw = j71_ios12();
        raw["layout"]["allocatedBytes"] = json!(12_642_488_320u64);
        raw["layout"]["minimumContainerBytes"] = json!(13_134_462_976u64);
        raw["layout"]["systemSnapshot"]["heldBytes"] = json!(18_981_322_752u64);
        let s = parse(raw);
        let l = s.layout.flow_layout();
        assert!(l.snapshot.is_some());
        assert_eq!((l.ipados_used_gb, l.ipados_kept_gb(), l.max_omarchy_gb()), (13, 14, 18));
        assert!(s.layout.apfs_bytes_for(18).is_ok());
    }

    #[test]
    fn a_snapshot_ios_runs_from_is_reported_but_not_removable() {
        let mut raw = j71_ios12();
        raw["layout"]["systemSnapshot"]["removable"] = json!(false);
        raw["layout"]["systemSnapshot"]["mountedAsSystem"] = json!(true);
        let l = parse(raw).layout.flow_layout();
        let snap = l.snapshot.clone().unwrap();
        assert!(snap.runs_from && !snap.removable);
        assert_eq!(l.snapshot_offer().map(|(_, o)| o), Some(orchard_flow::SnapshotOffer::RestartAndRemove));
    }

    #[test]
    fn a_snapshot_kept_for_another_reason_is_shown_with_it() {
        let mut raw = j71_ios12();
        raw["layout"]["systemSnapshot"]["removable"] = json!(false);
        raw["layout"]["systemSnapshot"]["reason"] = json!("iOS boots from orig-fs (the volume's boot marker names it).");
        let l = parse(raw).layout.flow_layout();
        let (_, offer) = l.snapshot_offer().unwrap();
        assert_eq!(offer, orchard_flow::SnapshotOffer::Kept);
        assert_eq!(orchard_flow::snapshot_body(&l, offer), "iOS boots from orig-fs (the volume's boot marker names it).");
        // Nothing to remove there: freeing space is the way on.
        assert!(orchard_flow::no_room_hint(&l).is_some_and(|h| h.starts_with("Delete some apps or files on your")));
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

    /// Apple TV HD on tvOS 14 and later (orchard#820): a second, small APFS
    /// partition for Apple's recovery system ends the disk.
    fn apple_tv() -> Value {
        let mut raw = snapshot();
        let layout = &mut raw["layout"];
        layout["sectorSize"] = json!(4096);
        layout["lastUsableLBA"] = json!(7_812_494);
        layout["backingPartitionID"] = json!("B");
        layout["partitions"] = json!([
            {"id": "B", "name": "Container", "bsdName": "disk0s1", "kind": "apfs", "firstLBA": 6, "lastLBA": 7_741_849, "typeGUID": "7C3457EF-0000-11AA-AA11-00306543ECAC", "contents": "APFS"},
            {"id": "R", "name": "RecoveryOSContainer", "bsdName": "disk0s2", "kind": "apfs", "firstLBA": 7_741_850, "lastLBA": 7_812_494, "typeGUID": "7C3457EF-0000-11AA-AA11-00306543ECAC", "contents": "APFS"}
        ]);
        layout["containerBytes"] = json!(7_741_844i64 * 4096);
        raw
    }

    #[test]
    fn the_apple_tv_recovery_container_is_never_split_or_replaced() {
        let s = parse(apple_tv());
        assert!(s.layout.following().is_empty());
        assert_eq!(s.layout.splittable_bytes(), 7_741_844 * 4096);
        let l = s.layout.flow_layout();
        assert!(l.outside.is_empty());
        assert_eq!(l.outside_bytes, 0);
        // After a split: the Linux partitions are replaced, the recovery container stays.
        let mut raw = apple_tv();
        raw["layout"]["partitions"][0]["lastLBA"] = json!(4_999_999);
        raw["layout"]["containerBytes"] = json!(4_999_994i64 * 4096);
        raw["layout"]["partitions"].as_array_mut().unwrap().extend([
            json!({"id": "C", "name": "boot", "bsdName": "disk0s3", "kind": "other", "firstLBA": 5_000_000, "lastLBA": 5_249_999, "typeGUID": "BC13C2FF-59E6-4262-A352-B275FD6F7172", "contents": "x"}),
            json!({"id": "D", "name": "omarchy-a", "bsdName": "disk0s4", "kind": "other", "firstLBA": 5_250_000, "lastLBA": 7_741_849, "typeGUID": "B921B045-1DF0-41C3-AF44-4C6F280D3FAE", "contents": "x"}),
        ]);
        let s = parse(raw);
        assert_eq!(s.layout.following(), vec!["C".to_string(), "D".to_string()]);
        assert_eq!(s.layout.splittable_bytes(), 7_741_844 * 4096, "the same however it is split");
        assert_eq!(s.layout.flow_layout().outside.len(), 2);
        assert_eq!(s.layout.flow_layout().outside_bytes, 2_741_850 * 4096);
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
        let op = |status: &str, message: Option<&str>| Operation { status: status.into(), message: message.map(Into::into), ..Default::default() };
        assert_eq!(
            unknown_outcome(&op("unknown", Some("The worker exited."))).as_deref(),
            Some("The worker exited. Restart your iPad, then try again.")
        );
        assert_eq!(unknown_outcome(&op("unknown", None)).as_deref(), Some("The split stopped. Restart your iPad, then try again."));
        assert!(unknown_outcome(&op("stopped", Some("Storage changed."))).is_none());
    }

    #[test]
    fn a_shrunk_apfs_in_its_old_partition_is_not_split_yet() {
        let mut raw = snapshot();
        // APFS shrunk to 4,000,000 blocks; its partition still reaches the end.
        raw["layout"]["containerBytes"] = json!(4_000_000i64 * 4096 - 97_656 * 4096);
        let s = parse(raw.clone());
        let bytes = s.layout.container_bytes;
        assert!(!s.layout.split_as(bytes), "the partition still has to shrink");
        // Both shrunk: done.
        raw["layout"]["partitions"][1]["lastLBA"] = json!(3_999_999);
        assert!(parse(raw).layout.split_as(bytes));
    }

    /// A running shrink as the helper sends it: the engine's whole record,
    /// of which the progress reads the sizes and times.
    fn running(observed: Option<i64>) -> Value {
        let mut raw = snapshot();
        let before = raw["layout"].clone();
        raw["capturedAt"] = json!(786_000_100.5);
        raw["operation"] = json!({
            "id": "0B5E", "requestID": "1C6F", "status": "running", "stepIndex": 1, "completedSteps": ["checking"],
            "startedAt": 786_000_100.5 - 720.0, "stepStartedAt": 786_000_000.0, "lastConfirmedAt": 786_000_096.5,
            "observedCapacityBytes": observed, "observedAt": 786_000_090.0, "workerPID": 412, "message": null,
            "apfsStep": {"number": 3, "plannedCount": 9, "fromBytes": 27_000_000_000i64, "targetBytes": 25_500_000_000i64,
                         "dataBudgetBytes": null, "previousCallSeconds": 61.5},
            "plan": {"id": "2D70", "request": {}, "before": before, "after": before, "targetBytes": 20_000_000_000i64,
                     "steps": ["checking", "resizingContainer", "shrinkPartition", "verifyLayout"]}
        });
        raw
    }

    /// The ramdisk route's record (ramdisk/orchard-ramdisk.c, operation_write):
    /// the whole shrink is one step, from plan.before, started at
    /// stepStartedAt, and its bound grows with it.
    #[test]
    fn the_ramdisk_route_shrink_is_bounded_by_its_size() {
        let gib = 1i64 << 30;
        let before = 120 * gib;
        let mut raw = snapshot();
        raw["capturedAt"] = json!(786_000_100.5);
        raw["operation"] = json!({
            "id": "ramdisk", "status": "running", "message": null,
            "plan": {"targetBytes": 56 * gib, "before": {"containerBytes": before}}, "observedCapacityBytes": 100 * gib,
            "startedAt": 786_000_000.0, "lastConfirmedAt": 786_000_090.0,
            "apfsStep": {"fromBytes": before, "targetBytes": 56 * gib}, "stepStartedAt": 786_000_030.0
        });
        let now = 1_765_000_000.;
        let p = parse(raw).progress(now).unwrap();
        assert_eq!((p.step_from_bytes, p.step_running_for(now as u64)), (Some(before as u64), Some(71)));
        // 64 GiB in one call: 3 h, not 45 min.
        assert_eq!(p.stuck_after(), 3 * 3600);
        assert_eq!(p.stuck(now as u64 + 46 * 60), None);
        assert_eq!(p.stuck(now as u64 + 3 * 3600).as_deref(), Some("A shrink step has run for 3 h 1 min without finishing."));
    }

    #[test]
    fn a_running_shrink_reports_how_far_it_got() {
        let s = parse(running(Some(27_000_000_000)));
        // This computer's clock is an hour off the device's: only the
        // differences count.
        let now = 1_765_000_000.;
        let p = s.progress(now).expect("a running shrink has progress");
        assert_eq!((p.before_bytes, p.target_bytes, p.measured_bytes), (31_600_000_000, 20_000_000_000, 27_000_000_000));
        assert_eq!(p.step_target_bytes, Some(25_500_000_000));
        assert_eq!(p.released_text(), "4.6 of 11.6 GB released");
        assert_eq!(p.percent(), 39);
        assert_eq!(p.confirmed_ago(now as u64), Some(4));
        assert_eq!(p.running_for(now as u64), Some(720));
        // Its step started 100.5 s before the snapshot: running, not stuck.
        assert_eq!(p.step_running_for(now as u64), Some(101));
        assert_eq!(p.stuck(now as u64), None);
        // A step that started 46 minutes before it is stuck.
        let mut raw = running(Some(27_000_000_000));
        raw["operation"]["stepStartedAt"] = json!(786_000_100.5 - 46.0 * 60.);
        let p = parse(raw).progress(now).unwrap();
        assert_eq!(p.stuck(now as u64).as_deref(), Some("A shrink step has run for 46 min without finishing."));
    }

    #[test]
    fn progress_needs_a_running_shrink_with_its_sizes() {
        // Nothing measured yet: nothing released.
        let p = parse(running(None)).progress(1e9).unwrap();
        assert_eq!((p.measured_bytes, p.percent()), (31_600_000_000, 0));
        // Older records without the before layout or times: none, or no times.
        let mut raw = running(Some(27_000_000_000));
        raw["operation"]["plan"].as_object_mut().unwrap().remove("before");
        assert!(parse(raw).progress(1e9).is_none());
        let mut raw = running(Some(27_000_000_000));
        for key in ["lastConfirmedAt", "startedAt", "stepStartedAt", "apfsStep"] {
            raw["operation"].as_object_mut().unwrap().remove(key);
        }
        raw.as_object_mut().unwrap().remove("capturedAt");
        let p = parse(raw).progress(1e9).unwrap();
        assert_eq!((p.confirmed_at, p.started_at, p.step_started_at, p.step_target_bytes), (None, None, None, None));
        // Finished, stopped, or growing: none.
        let mut raw = running(Some(20_000_000_000));
        raw["operation"]["status"] = json!("completed");
        assert!(parse(raw).progress(1e9).is_none());
        let mut raw = running(None);
        raw["operation"]["plan"]["targetBytes"] = json!(40_000_000_000i64);
        assert!(parse(raw).progress(1e9).is_none());
    }
}
