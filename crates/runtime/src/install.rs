//! Carries out the install over the install system's raw USB receiver
//! (`docs/install-protocol.md`): reads the layout, plans, stages the layer and
//! firmware while the user fills in the account, then stages the secrets and
//! streams the root image. Runs on its own thread; everything it learns goes
//! back to the flow as events.
use crate::exec::Executor;
use crate::release::Release;
use orchard_boards::install_env;
use orchard_boards::install_plan::{self, Layout as Gpt, Sizes, XBOOTLDR};
use orchard_cache::{Code, Error, Result};
use orchard_flow::agreed::Approval;
use orchard_flow::{Account, Device, Event, Layout, Partition};
use orchard_usb::install::{self as proto, Failure, Phase, Session};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A wall-clock stamp for timing lines (HH:MM:SS.mmm, UTC), so the
/// installer's and the app's lines line up.
pub fn stamp() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let s = d.as_secs() % 86_400;
    format!("{:02}:{:02}:{:02}.{:03}", s / 3600, s / 60 % 60, s % 60, d.subsec_millis())
}

/// One timing line: what, how much, how long, how fast.
fn timed(what: &str, bytes: u64, started: std::time::Instant) {
    let secs = started.elapsed().as_secs_f64();
    let mb = bytes as f64 / 1e6;
    orchard_cache::note!("{} timing: {what}: {mb:.1} MB in {secs:.1} s ({:.1} MB/s)", stamp(), mb / secs.max(0.001));
}

/// The device's writer's result as one line: where the image write's time
/// went (reading back, writing, flushing) and how much it wrote.
fn writer_timing(writer: &Value) -> String {
    let n = |key: &str| writer.get(key).and_then(Value::as_f64).unwrap_or(0.);
    let mb = |key: &str| n(key) / 1e6;
    format!(
        "device write: {:.1} s in all, reading {:.1} s, writing {:.1} s, flushing {:.1} s; \
         {:.1} MB compared, {:.1} MB skipped, {:.1} MB written",
        n("total_s"), n("read_s"), n("write_s"), n("flush_s"),
        mb("compared_bytes"), mb("skipped_bytes"), mb("written_bytes"),
    )
}

/// A return to iOS needs the target ECID from USB or lockdown. On older phones
/// the USB serial is a hashed UDID and the port alone cannot identify the phone.
pub(crate) fn back_in_ios(watcher: &crate::Watcher, listing: &[orchard_usb::Device], id: &orchard_flow::DeviceId) -> bool {
    listing.iter().any(|d| d.mode == orchard_usb::Mode::Normal &&
        watcher.ecid(d).is_some_and(|ecid| crate::ecid_key(&ecid) == id.0))
}

/// Where staged files land on the device.
const STAGING: &str = "/run/orchard";
const LAYER: &str = "platform.tar.gz";
const FIRMWARE: &str = "firmware.tar.gz";
const SECRETS: &str = "secrets.json";

/// The plan's `kernel_package`: the root's own kernel package, staged by
/// its file name in /run/orchard, which the install's package manager
/// installs in place of the layer's files.
pub(crate) fn kernel_package_plan(pkg: &crate::kernel_package::Package) -> Value {
    json!({
        "path": format!("{STAGING}/{}", pkg.file),
        "base": pkg.base,
        "bytes": pkg.bytes,
        "sha256": pkg.sha256,
        "version": pkg.version,
    })
}

/// The 32-bit boards' FunctionFS OUT side (their DWC2 controller) loses
/// framing after an idle account screen.
const ARM32_KEEPALIVE: Duration = Duration::from_secs(1);

/// Once the install system said done it restarts the device (into the
/// installed system, or iOS): nothing is kept alive or asked any more.
fn idle_keepalive(arm32: bool, done: bool) -> Option<Duration> {
    (arm32 && !done).then_some(ARM32_KEEPALIVE)
}

/// How often the worker looks at a device that is finishing the install.
const FINISH_WATCH: Duration = Duration::from_secs(5);
/// How often the run log says which finishing step the device is on and
/// when it was last heard, so a log of a long step shows whether the device
/// still sent its heartbeats.
const FINISH_NOTE_EVERY: Duration = Duration::from_secs(60);
/// The longest one finishing step may take while the device still sends its
/// heartbeats. Nothing on the device ends Orchard's own finishing program
/// (orchard-install-usb.c, OWN_FINISH_LIMIT), and its slowest step installs
/// the kernel package on the slowest boards in minutes: half an hour is far
/// above that and still an end, not a wait for good (orchard#1141).
const FINISH_STEP_LIMIT: Duration = Duration::from_secs(30 * 60);

/// The finishing step the device is on (None: not named yet, as after a
/// fresh session), and since when. Set from the session's events.
type Finishing = Arc<Mutex<Option<(Option<String>, Instant)>>>;

/// What a look at a finishing device finds.
#[derive(Debug, PartialEq)]
enum Watch {
    Fine,
    /// Time for a line in the run log.
    Note,
    /// Nothing heard for [`proto::SILENCE`]: the device stopped answering.
    Silent,
    /// Heard, but the step has run for [`FINISH_STEP_LIMIT`].
    TooLong,
}

/// `silent`: since the device was last heard; `step_for`: since its step
/// started; `since_note`: since the last line in the run log.
fn watch(silent: Duration, step_for: Duration, since_note: Duration) -> Watch {
    if silent >= proto::SILENCE {
        Watch::Silent
    } else if step_for >= FINISH_STEP_LIMIT {
        Watch::TooLong
    } else if since_note >= FINISH_NOTE_EVERY {
        Watch::Note
    } else {
        Watch::Fine
    }
}

/// A step's name for people: `firmware`, or `finishing` while unnamed.
fn step_name(step: &Option<String>) -> &str {
    step.as_deref().unwrap_or("finishing")
}

fn same_enumeration(current: &orchard_usb::Device, next: &orchard_usb::Device) -> bool {
    current.location == next.location
        && current.address == next.address
        && current.system == next.system
        && current.identity.ecid == next.identity.ecid
}

pub enum Job {
    /// The install system of `device` showed up: open it and report.
    Open { usb: Box<orchard_usb::Device>, device: Device },
    /// The same on a session of its own, whatever is open: what the install
    /// goes into changed (a disk file chosen since).
    Reopen { usb: Box<orchard_usb::Device>, device: Device },
    /// The CLI is waiting for iOS. Release the receiver so another session may open it.
    Close,
    /// Plan and stage everything but the account.
    Prepare,
    /// Stage the secrets and stream the image.
    Start(Account),
    /// Stream again from the start after a cut-off.
    Restart,
    /// What the install may do to the device's storage, as the flow has
    /// it now (`Flow::approval`); None: nothing. The worker holds its own
    /// readings against it ([`may_write`], [`may_take_whole`]).
    Approval(Option<Approval>),
}

/// What the worker says when it refuses to write.
pub const NOT_APPROVED: &str = "the storage isn't the one that was approved: nothing was written";

/// Whether the worker may prepare or write on `read`, its own last reading
/// of `device`'s storage: only with an approval for this device whose
/// layout is exactly that reading.
fn may_write(approval: Option<&Approval>, device: Option<&Device>, read: Option<&Layout>) -> bool {
    match (approval, device, read) {
        (Some(approval), Some(device), Some(read)) => approval.device == device.id && approval.place.as_ref() == Some(read),
        _ => false,
    }
}

/// Whether the worker may read `plain`, `device`'s storage with its own
/// system still there, as all room and plan the erase: only with an
/// approval for this device that names what goes, and only where the
/// table it reads is what was named.
fn may_take_whole(approval: Option<&Approval>, device: Option<&Device>, plain: &Layout) -> bool {
    match (approval, device) {
        (Some(Approval { device: approved, whole: Some(named), .. }), Some(device)) => *approved == device.id && named.holds(plain),
        _ => false,
    }
}

/// Starts the worker; jobs go in, flow events come out.
pub fn spawn(executor: Executor, events: Sender<Event>) -> Sender<Job> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || Worker { executor, events, usb: None, session: None, receiver_failed: Arc::default(), device: None, arm32: false, gpt: None, file_root: None, approval: None, read: None, said: None, table: None, protocol_retried: false, silence_retried: false, lost_to: None, current: None, disk: None, disk_chosen: None, done: Arc::default(), finishing: Arc::default(), finish_noted: None, unit_files: None, emmc: false, in_place: None, #[cfg(test)] connect_hook: None }.run(rx));
    tx
}

struct Worker {
    executor: Executor,
    /// The install system's USB device, to start a fresh session on.
    usb: Option<orchard_usb::Device>,
    events: Sender<Event>,
    session: Option<Session>,
    /// The reader already reported a terminal failure while a USB write was outstanding.
    receiver_failed: Arc<AtomicBool>,
    device: Option<Device>,
    /// The device's chip is a 32-bit one (A4 to A6), whose USB link needs
    /// smaller messages and keep-alives.
    arm32: bool,
    gpt: Option<Gpt>,
    /// For `install --disk`: where in the disk file the plan put the root
    /// partition (byte offset and length), which the computer writes itself.
    file_root: Option<(u64, u64)>,
    /// What the flow approved ([`Job::Approval`]).
    approval: Option<Approval>,
    /// The last reading sent to the flow, and the table it was made from.
    read: Option<Layout>,
    /// What the open session said of the storage (its reading, or that it
    /// can't be read): said again to a device that left USB for a moment
    /// and is back as it was, whose session stays open.
    said: Option<Event>,
    table: Option<Gpt>,
    /// A fresh session was already tried after a protocol error.
    protocol_retried: bool,
    /// Likewise after the install system went silent.
    silence_retried: bool,
    /// What ended the session the fresh one replaced: the cause to report if
    /// the fresh session fails too (its own error is then only what followed).
    lost_to: Option<String>,
    /// The plan or start job running, to run again on a fresh session that
    /// finds nothing written yet (the old one broke before the plan landed).
    current: Option<Interrupted>,
    /// The disk file being served, and what stops serving it (`--disk`).
    disk: Option<(std::path::PathBuf, Arc<AtomicBool>)>,
    /// The disk file this install goes into, once named and made: an install
    /// system started again takes it without asking again.
    disk_chosen: Option<std::path::PathBuf>,
    /// The session's install system said done (set from its events): the
    /// device leaving after that is the restart, not a failure.
    done: Arc<AtomicBool>,
    /// The finishing step the session's install system is on, once the
    /// root is written, until done or failed ([`Worker::watch_finishing`]).
    finishing: Finishing,
    /// When the run log last said where the finishing stands.
    finish_noted: Option<Instant>,
    /// The phone's own firmware files (its recipe's `unit` section), copied
    /// from its iOS volumes once per install, by the device's ECID: the
    /// firmware staged and the plan's hash of it both carry them.
    unit_files: Option<(String, Vec<(String, Vec<u8>)>)>,
    /// The install writes the device's whole eMMC from here
    /// ([`crate::mediatek_emmc`]): no plan, no stream; the receiver's session
    /// only says which device it is.
    emmc: bool,
    /// A board whose table stays as its maker made it (`install.toml`, a
    /// phone): the partitions the system takes there, and the kernel
    /// arguments its bootloader passes on as they are (lk2nd's extlinux).
    in_place: Option<InPlace>,
    #[cfg(test)]
    connect_hook: Option<Box<dyn FnMut(&orchard_usb::Device, &Device) -> std::result::Result<orchard_usb::install::Info, Fail> + Send>>,
}

/// An install into partitions that stay (`install.toml`).
#[derive(Clone)]
struct InPlace {
    data: orchard_boards::catalog::InstallData,
    /// The board's own kernel arguments (android-boot.toml's `cmdline`),
    /// which the RAM boot adds to the image: an installed system's entry
    /// carries them, since nothing adds them there.
    cmdline: Option<String>,
    /// Where U-Boot unpacks the kernel, on a board that starts from it.
    kernel_address: Option<u32>,
}

#[derive(Clone)]
enum Interrupted {
    Prepare,
    Start(Account),
}

/// The receiver's feature for a plan with `erase` (orchard docs/install-protocol.md).
const ERASE: &str = "erase";
/// The receiver's feature for a plan whose partitions stay where they are.
const IN_PLACE: &str = "in-place";
/// The receiver's feature for a plan whose entry goes beside U-Boot.
const U_BOOT: &str = "u-boot";
/// Why an install into partitions that stay stops on a receiver without it.
const IN_PLACE_UNSUPPORTED: &str = "This system's install tools can't install into the partitions this device keeps. Nothing was changed; a newer release of the system can.";
/// The receiver's feature: a plan whose `finish` is `own` (a system that
/// brings its own kernel and finishing program, [`Release::finishes_itself`]).
const OWN_FINISH: &str = "own-finish";
const OWN_FINISH_UNSUPPORTED: &str = "This Orchard build's install tools can't install a system that brings its own kernel. Nothing was changed; a newer Orchard build can.";
/// Why a whole-disk install stops on an install system without `erase`.
/// Why an install stops on an account that isn't the release's: none for a
/// system that has one, one for a system that has none, or an incomplete
/// one. The flow lets none of them through; this is the last check before
/// the plan.
const ACCOUNT_NOT_THE_RELEASES: &str = "The account isn't the one this system asks for. Nothing was changed; start the install again.";
/// Why an install stops where this computer's adb key can't be read or made.
const NO_ADB_KEY: &str = "USB debugging can't be allowed from this computer. Nothing was changed.";
/// Why an install onto a whole eMMC stops for a system with its own kernel
/// or with USB debugging: that install finishes the root with Orchard's
/// program on this computer's side and knows neither.
fn emmc_unsupported(system: &str) -> String {
    format!("{system} can't be installed on this device yet: it brings its own kernel or takes USB debugging, which the install onto a whole storage doesn't set up. Nothing was changed.")
}

/// Whether a refusal with this message came before anything was written
/// or planned.
fn untouched(message: &str) -> bool {
    [WHOLE_DISK_UNSUPPORTED, OWN_FINISH_UNSUPPORTED, ACCOUNT_NOT_THE_RELEASES].contains(&message) || message.starts_with(NO_ADB_KEY)
}

/// The account as the release has it: none exactly where the release has
/// none, else a complete one.
fn account_fits(release: &Release, account: &Account) -> bool {
    account.none == release.no_account && account.valid()
}

const WHOLE_DISK_UNSUPPORTED: &str = "This system's install tools can't erase iPadOS yet. Nothing was changed; a newer release of the system can.";

/// An install into a disk file (`--disk`) goes only into that file. The
/// install system reports the disk it reads; the attached file is a network
/// block device there (`orchard-disk-usb` attaches it as `/dev/nbdN`) of
/// exactly the file's size (its Hello says so, `orchard_usb::disk`). A size
/// alone could be the device's own storage by chance. Any other disk
/// is the device's own storage, read by an install system that didn't
/// attach the file (one from before installs into a disk file, tools#103):
/// planning on it would ask for a split, or write into iPadOS's storage.
fn check_disk_file(gpt: &Gpt, file: Option<&Path>) -> Result<()> {
    let Some(file) = file else { return Ok(()) };
    let bytes = std::fs::metadata(file).map_err(|e| Error::new(Code::Io, format!("{}: {e}", file.display())))?.len();
    let attached = gpt.disk.path.strip_prefix("/dev/nbd").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if attached && gpt.disk.bytes == bytes {
        return Ok(());
    }
    Err(Error::new(
        Code::Unsupported,
        format!(
            "The install system read {} instead of the disk file {}: this system's install tools can't install into a disk file. Nothing was changed; a newer release of the system can.",
            gpt.disk.path,
            file.display()
        ),
    ))
}

/// A partition that is the installer's (Linux or its boot partition); every
/// other one is iPadOS's.
fn is_ours(p: &install_plan::Partition) -> bool {
    let kind = p.kind.to_ascii_lowercase();
    kind == install_plan::ROOT_ARM64 || kind == install_plan::LINUX_DATA || kind == XBOOTLDR
}

/// Where the plan puts the system ([`install_plan::choose`]): the least it
/// needs doesn't change which place that is, only whether it is enough.
fn goes(gpt: &Gpt) -> Option<orchard_flow::Goes> {
    if gpt.lwvm() {
        return lwvm_goes(gpt);
    }
    let target = install_plan::choose(gpt, 0).ok()?;
    let at = |number: u64| gpt.partitions.iter().filter(|p| is_ours(p)).position(|p| p.number == number);
    Some(orchard_flow::Goes {
        bytes: target.bytes(gpt.disk.sector).saturating_sub(if target.creates_boot { install_plan::BOOT_BYTES } else { 0 }),
        replaces: match &target.kind {
            install_plan::Kind::Replace(part) => at(part.number),
            install_plan::Kind::Free => None,
        },
        boot: gpt.boot_partition().ok().flatten().and_then(|boot| at(boot.number)),
    })
}

/// [`goes`] on a 32-bit device's LwVM disk: a Linux partition is replaced or
/// free space taken, and every other partition stays. A new boot partition
/// comes out of the system's own place, but for a replaced partition with a
/// free run beside it that holds one.
fn lwvm_goes(gpt: &Gpt) -> Option<orchard_flow::Goes> {
    let target = install_plan::choose(gpt, 0).ok()?;
    let sector = gpt.disk.sector;
    let at = |number: u64| gpt.partitions.iter().filter(|p| is_ours(p)).position(|p| p.number == number);
    let boot = gpt.partitions.iter().find(|p| p.kind.eq_ignore_ascii_case(XBOOTLDR) && p.attributes == 0);
    let replaces = matches!(target.kind, install_plan::Kind::Replace(_));
    let elsewhere = replaces && (gpt.disk.entries.unwrap_or(0) >= 8 || gpt.free.iter().any(|f| f.blocks * sector >= install_plan::LWVM_BOOT_BYTES));
    let gives = if boot.is_some() || elsewhere { 0 } else { install_plan::LWVM_BOOT_BYTES };
    Some(orchard_flow::Goes {
        bytes: target.bytes(sector).saturating_sub(gives),
        replaces: match &target.kind {
            install_plan::Kind::Replace(part) => at(part.number),
            install_plan::Kind::Free => None,
        },
        boot: boot.and_then(|boot| at(boot.number)),
    })
}

/// The flow's view of the disk: iPadOS is what the installer never touches;
/// everything else, free space included, becomes Omarchy's.
pub fn flow_layout(gpt: &Gpt) -> Layout {
    let gb = |blocks: u64| ((blocks * gpt.disk.sector) as f64 / 1e9).round() as u32;
    let total = if gpt.disk.bytes > 0 { (gpt.disk.bytes as f64 / 1e9).round() as u32 } else {
        gb(gpt.partitions.iter().map(|p| p.blocks).sum::<u64>() + gpt.free.iter().map(|f| f.blocks).sum::<u64>())
    };
    let ours = is_ours;
    let ipados: u64 = gpt.partitions.iter().filter(|p| !ours(p)).map(|p| p.blocks).sum();
    let outside = gpt
        .partitions
        .iter()
        .filter(|p| ours(p))
        .map(|p| Partition {
            name: p
                .label
                .clone()
                // A FAT without a name says so in its name's place.
                .filter(|l| !l.is_empty() && l != "NO NAME")
                .or_else(|| Some(p.name.clone()).filter(|n| !n.is_empty()))
                .unwrap_or_else(|| format!("partition {}", p.number)),
            filesystem: p.fs.clone().unwrap_or_else(|| "unknown".into()),
            gb: gb(p.blocks),
        })
        .collect();
    // In bytes too: whether the system fits is not a matter of rounding.
    let blocks = |all: u64| all * gpt.disk.sector;
    let goes = goes(gpt);
    let disk = match gpt.disk.bytes {
        0 => blocks(gpt.partitions.iter().map(|p| p.blocks).sum::<u64>() + gpt.free.iter().map(|f| f.blocks).sum::<u64>()),
        bytes => bytes,
    };
    Layout { total_gb: total, ipados_gb: gb(ipados), ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside, goes, outside_bytes: disk.saturating_sub(blocks(ipados)), stays: vec![] }
}

/// The flow's view of a whole eMMC the system takes (11.8f): all of it,
/// nothing kept, no partition of the system's own yet.
pub fn emmc_layout(bytes: u64) -> Layout {
    Layout {
        total_gb: (bytes as f64 / 1e9).round() as u32,
        ipados_gb: 0,
        ipados_used_gb: 0,
        ipados_floor_gb: 0,
        exact: None,
        snapshot: None,
        outside: Vec::new(),
        goes: None, outside_bytes: bytes,
        stays: vec![],
    }
}

/// The flow's view of a disk whose table stays: the partitions the system
/// takes are what it erases and gets; every other one stays as it is, as
/// iPadOS does on an iPad.
pub fn in_place_layout(
    gpt: &Gpt,
    root: &install_plan::Partition,
    boot: Option<&install_plan::Partition>,
) -> Layout {
    let ours: Vec<&install_plan::Partition> = std::iter::once(root).chain(boot).collect();
    let bytes = |blocks: u64| blocks * gpt.disk.sector;
    let gb = |blocks: u64| (bytes(blocks) as f64 / 1e9).round() as u32;
    let kept: u64 = gpt
        .partitions
        .iter()
        .filter(|p| !ours.iter().any(|o| o.number == p.number))
        .map(|p| p.blocks)
        .sum();
    Layout {
        total_gb: (gpt.disk.bytes as f64 / 1e9).round() as u32,
        ipados_gb: gb(kept),
        ipados_used_gb: 0,
        ipados_floor_gb: 0,
        exact: None,
        snapshot: None,
        outside: ours
            .iter()
            .map(|p| Partition {
                name: p.name.clone(),
                filesystem: p.fs.clone().unwrap_or_else(|| "unknown".into()),
                gb: gb(p.blocks),
            })
            .collect(),
        goes: None, outside_bytes: ours.iter().map(|p| bytes(p.blocks)).sum(),
        stays: vec![],
    }
}

/// The disk as the install system found it, for the run log: what a
/// "no room" or a plan failure is read against.
fn describe_disk(gpt: &Gpt, layout: &Layout) -> String {
    let gb = |blocks: u64| (blocks * gpt.disk.sector) as f64 / 1e9;
    let theirs = orchard_flow::device_os();
    let parts: Vec<String> = gpt
        .partitions
        .iter()
        .map(|p| format!("{} \"{}\" {} {:.1} GB", p.number, p.name, if is_ours(p) { "ours" } else { theirs }, gb(p.blocks)))
        .collect();
    let free: Vec<String> = gpt.free.iter().map(|f| format!("{:.1} GB", gb(f.blocks))).collect();
    let mut text = format!(
        "disk {:.1} GB ({}), partitions [{}], free [{}], outside {theirs} {:.1} GB",
        gpt.disk.bytes as f64 / 1e9,
        gpt.disk.table.as_deref().unwrap_or("gpt"),
        parts.join(", "),
        free.join(", "),
        layout.outside_bytes as f64 / 1e9
    );
    for unusable in &gpt.unusable {
        text.push_str(&format!("; {unusable}"));
    }
    text
}

impl Worker {
    fn run(mut self, jobs: Receiver<Job>) {
        loop {
            // After the receiver's terminal failure nothing more goes to it:
            // any request there could cancel the phone's reboot.
            // A whole-eMMC install asks the receiver nothing after the start: no keep-alive.
            let live = self.session.is_some() && !self.receiver_failed.load(Ordering::Acquire) && !self.emmc;
            let keepalive = live.then(|| idle_keepalive(self.arm32, self.done())).flatten();
            // A device finishing the install is asked nothing (on 32-bit
            // boards, only the keep-alive): its heartbeats alone say it is
            // there, so they are looked at, on every board.
            let watching = live && !self.done() && self.finishing.lock().unwrap().is_some();
            let job = match keepalive.or(watching.then_some(FINISH_WATCH)) {
                Some(every) => match jobs.recv_timeout(every) {
                    Ok(job) => job,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // A read-only request keeps both directions active.
                        if keepalive.is_some() {
                            if let Some(session) = self.session.as_mut() {
                                if let Err(error) = session.info() {
                                    self.report_failure(Fail::Proto(error));
                                    continue;
                                }
                            }
                        }
                        if watching {
                            if let Some(silent) = self.session.as_ref().map(Session::silent_for) {
                                self.watch_finishing(silent);
                            }
                        }
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
                None => match jobs.recv() {
                    Ok(job) => job,
                    Err(_) => break,
                },
            };
            let result = match job {
                Job::Open { usb, device } => self.open(&usb, device),
                Job::Reopen { usb, device } => {
                    self.session = None;
                    self.open(&usb, device)
                }
                Job::Close => {
                    self.session = None;
                    continue;
                }
                // Nothing to stage: the computer writes the eMMC itself at Install.
                Job::Prepare if self.emmc => continue,
                Job::Prepare => {
                    self.current = Some(Interrupted::Prepare);
                    self.prepare()
                }
                Job::Start(account) if self.emmc => {
                    self.start_emmc(&account);
                    continue;
                }
                Job::Start(account) => {
                    self.current = Some(Interrupted::Start(account.clone()));
                    self.start(&account)
                }
                Job::Restart => self.stream(),
                Job::Approval(approval) => {
                    let whole = |a: &Option<Approval>| a.as_ref().and_then(|a| a.whole.clone().map(|named| (a.device.clone(), named)));
                    let changed = whole(&self.approval) != whole(&approval);
                    self.approval = approval;
                    // The whole disk approved, withdrawn, or approved as
                    // something else: the open session reads the disk again
                    // under the approval as it is now. What it read under
                    // the one before is nobody's reading any more.
                    if !changed || self.session.is_none() {
                        continue;
                    }
                    (self.read, self.gpt, self.said) = (None, None, None);
                    self.current = None;
                    match self.session().and_then(|s| Ok(s.info()?.phase)) {
                        Ok(Phase::Ready) => self.inspect(),
                        Ok(_) => continue,
                        Err(e) => Err(e),
                    }
                }
            };
            if let Err(e) = result {
                self.report_failure(e);
            }
            self.current = None;
        }
    }

    fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// The storage as read, to the flow: with the device it is of (more
    /// than one install system can be on USB), and kept as the one reading
    /// the worker writes on.
    /// What the worker makes of `table`, the device's partition table as
    /// it is, under the approval it holds at this moment: the table a plan
    /// is made on, what that plan erases, and whether it is the whole
    /// disk. Nothing of this is kept: a reading and a plan each ask again,
    /// so an approval that was withdrawn or changed since erases nothing.
    fn derive(&self, table: &Gpt) -> std::result::Result<(Gpt, Vec<Value>, bool), Fail> {
        let others = table.partitions.iter().any(|p| !is_ours(p));
        if !others || !may_take_whole(self.approval.as_ref(), self.device.as_ref(), &flow_layout(table)) {
            return Ok((table.clone(), Vec::new(), false));
        }
        let (whole, erase) = install_plan::whole_disk(table)?;
        Ok((whole, erase, true))
    }

    fn send_reading(&mut self, layout: Layout) {
        self.send_read(layout, false)
    }

    /// `whole`: read as all room under an approval of the whole disk; the
    /// flow takes such a reading only while it holds that approval.
    fn send_read(&mut self, layout: Layout, whole: bool) {
        let Some(device) = self.device.as_ref().map(|d| d.id.clone()) else {
            orchard_cache::note!("{} install: a reading for no device is not reported", stamp());
            return;
        };
        self.read = Some(layout.clone());
        let event = match whole {
            true => Event::EnvReadWhole { device, layout },
            // What it is of: the disk file this computer serves, or the
            // device's own storage. The flow takes only the one its
            // install is for.
            false if self.disk.is_some() => Event::DiskRead { device, layout },
            false => Event::EnvRead { device, layout },
        };
        self.said = Some(event.clone());
        self.send(event);
    }

    /// Refuses unless the flow approved exactly the reading the worker
    /// last sent, for this device ([`may_write`]).
    fn approved(&self) -> std::result::Result<(), Fail> {
        match may_write(self.approval.as_ref(), self.device.as_ref(), self.read.as_ref()) {
            true => Ok(()),
            false => {
                orchard_cache::note!("{} install: refused: approved {:?}, read {:?}", stamp(), self.approval, self.read);
                Err(Fail::Other(Error::new(Code::Refused, NOT_APPROVED)))
            }
        }
    }

    fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// One look at a device finishing the install, last heard `silent`
    /// ago: a device that stopped sending its heartbeats is silent as a
    /// request's timeout is (one fresh session, then "stopped answering");
    /// a step that doesn't end while they come is reported at
    /// [`FINISH_STEP_LIMIT`]. Either way nothing waits for good.
    fn watch_finishing(&mut self, silent: Duration) {
        let Some((step, since)) = self.finishing.lock().unwrap().clone() else { return };
        let noted = self.finish_noted.map_or(Duration::MAX, |t| t.elapsed());
        let name = step_name(&step).to_owned();
        match watch(silent, since.elapsed(), noted) {
            Watch::Fine => {}
            Watch::Note => {
                orchard_cache::note!("{} install: finishing step {name} for {} s; the install system was last heard {:.1} s ago", stamp(), since.elapsed().as_secs(), silent.as_secs_f64());
                self.finish_noted = Some(Instant::now());
            }
            Watch::Silent => {
                orchard_cache::note!("{} install: nothing heard from the install system for {} s, in finishing step {name} (for {} s)", stamp(), silent.as_secs(), since.elapsed().as_secs());
                self.report_failure(Fail::Proto(Failure::Usb(orchard_usb::Error {
                    action: "finishing",
                    kind: orchard_usb::Kind::Timeout,
                    detail: format!("the install system went silent in finishing step {name}"),
                })));
            }
            Watch::TooLong => {
                orchard_cache::note!("{} install: finishing step {name} has not ended in {} s; the install system was last heard {:.1} s ago", stamp(), since.elapsed().as_secs(), silent.as_secs_f64());
                *self.finishing.lock().unwrap() = None;
                self.send(Event::InstallRefused(format!(
                    "the install system's finishing step {name} has not ended in {} minutes",
                    FINISH_STEP_LIMIT.as_secs() / 60
                )));
            }
        }
    }

    /// The root is written: the device finishes the install from here.
    fn finishing_starts(&mut self) {
        let mut finishing = self.finishing.lock().unwrap();
        if finishing.is_none() {
            *finishing = Some((None, Instant::now()));
        }
        self.finish_noted = Some(Instant::now());
    }

    fn report_failure(&mut self, e: Fail) {
        // After done the install system restarts the device, and a request
        // still on its way (a 32-bit board's keep-alive) fails as it goes:
        // the install succeeded, so nothing is reported or retried.
        if self.done() {
            orchard_cache::note!("install: after done, the device left: {e}");
            self.session = None;
            return;
        }
        if self.receiver_failed.load(Ordering::Acquire) {
            // Reopening after the terminal event would cancel the phone's reboot.
            self.session = None;
            return;
        }
        match e {
            // Silent while still on USB: one fresh session, then it is reported
            // (a cable pulled shows up on USB by itself; the device keeps going).
            Fail::Proto(Failure::Usb(e)) if e.kind == orchard_usb::Kind::Timeout => {
                orchard_cache::note!("{} install: the session timed out: {e}", stamp());
                self.session = None;
                if self.silence_retried {
                    self.send(Event::InstallRefused(format!("the install system stopped answering: {e}")));
                } else {
                    self.silence_retried = true;
                    self.lost_to = Some(e.to_string());
                    self.reopen();
                }
            }
            // Disconnected. Unplugged: USB reports it and the flow follows.
            // Still attached (the session broke, the device didn't): one
            // fresh session, then it is reported, never left hanging silently.
            Fail::Proto(f) if f.lost() => {
                orchard_cache::note!("install: the session was lost: {f}");
                self.session = None;
                let attached = self.usb.as_ref().is_some_and(|usb| {
                    orchard_usb::list().is_ok_and(|all| all.iter().any(|d| d.location == usb.location && d.system == usb.system))
                });
                if !attached {
                    return;
                }
                if self.silence_retried {
                    self.send(Event::InstallRefused(format!("the connection to the install system broke: {f}")));
                } else {
                    self.silence_retried = true;
                    self.lost_to = Some(f.to_string());
                    self.reopen();
                }
            }
            // The framing is lost: only a fresh session (SET_INTERFACE) helps.
            // Once: a second one in a row is reported, not retried for ever.
            Fail::Proto(Failure::Refused(r)) if r.code == "protocol" && self.protocol_retried => {
                orchard_cache::note!("install: protocol error again: {}", r.message);
                self.send(Event::InstallRefused(format!("the install system refused the installer's messages: {}", r.message)));
            }
            Fail::Proto(Failure::Refused(r)) if r.code == "protocol" => {
                orchard_cache::note!("install: protocol error: {}", r.message);
                self.protocol_retried = true;
                self.session = None;
                if let (Some(usb), Some(device)) = (self.usb.clone(), self.device.clone()) {
                    if let Err(e) = self.open(&usb, device) {
                        self.report_failure(e);
                    }
                }
            }
            Fail::Proto(Failure::Refused(r)) if r.code == "layout-changed" => {
                // Inspect again and let the flow decide anew; refused at
                // Install (the plan is written then), it says so.
                if let Err(e) = self.inspect() {
                    self.send(Event::ChainFailed(e.to_string()));
                } else if matches!(self.current, Some(Interrupted::Start(_))) {
                    self.send(Event::InstallRefused("The storage changed since it was read. Try again.".into()));
                }
            }
            // Refused before any plan: nothing was written.
            Fail::Other(e) if untouched(&e.message) => self.send(Event::InstallRefusedUntouched(e.to_string())),
            e => {
                orchard_cache::note!("install: {e}");
                // After a lost session, the first failure is the cause.
                match self.lost_to.take() {
                    Some(first) => {
                        orchard_cache::note!("install: the session before this one was lost: {first}");
                        self.send(Event::InstallRefused(format!("{first}; picking the install up again failed: {e}")));
                    }
                    None => self.send(Event::InstallRefused(e.to_string())),
                }
            }
        }
    }

    /// A fresh session on the same install system. When it finds nothing
    /// written yet, the interrupted plan or start job runs again on it (later
    /// phases are picked up by the events open sends).
    fn reopen(&mut self) {
        let (Some(usb), Some(device)) = (self.usb.clone(), self.device.clone()) else { return };
        let result = match self.current.take() {
            None => self.open(&usb, device).map(drop),
            // The job carries on by itself on the fresh session; no phase
            // events, so nothing else starts streaming alongside it.
            Some(job) => self.connect(&usb, device).and_then(|info| match (info.phase, job) {
                (Phase::Ready, Interrupted::Prepare) => self.inspect_quietly().and_then(|_| self.prepare()),
                (Phase::Ready, Interrupted::Start(account)) => {
                    self.inspect_quietly()?;
                    self.prepare()?;
                    self.start(&account)
                }
                (Phase::Planned | Phase::StreamIncomplete, Interrupted::Prepare) => self.stage(),
                (Phase::Planned | Phase::StreamIncomplete, Interrupted::Start(account)) => self.start(&account),
                _ => {
                    self.report(info);
                    Ok(())
                }
            }),
        };
        match result {
            // Picked up: what ended the old session is no longer the cause of anything.
            Ok(()) => self.lost_to = None,
            Err(e) => self.report_failure(e),
        }
    }

    fn session(&mut self) -> std::result::Result<&mut Session, Fail> {
        self.session.as_mut().ok_or(Fail::Other(Error::new(Code::NotFound, "the install system is not connected")))
    }

    /// The flow forgot what was said of a device that left USB, if only for
    /// a moment: said again, while nothing is approved yet.
    fn say_again(&self) {
        if let Some(said) = self.said.clone().filter(|_| self.approval.is_none() && !self.done()) {
            self.send(said);
        }
    }

    /// Opens the session and reports by the device's phase.
    fn open(&mut self, usb: &orchard_usb::Device, device: Device) -> std::result::Result<(), Fail> {
        // Selecting the receiver interface starts a new protocol session. A
        // repeated Attached event for this enumeration keeps its live owner.
        if self.session.is_some() && self.usb.as_ref().is_some_and(|current| same_enumeration(current, usb)) {
            self.say_again();
            return Ok(());
        }
        // Another session: what the one before read is no reading of this one.
        (self.read, self.table, self.said) = (None, None, None);
        let info = match self.connect(usb, device.clone()) {
            // Serving another disk: started again, it comes back by itself
            // (the stick in its boot ROM's download mode), and the flow
            // starts it for this disk from there.
            Err(Fail::Restart(why)) => {
                orchard_cache::note!("{} install: the install system running on the device has another disk ({why}): restarting it", stamp());
                self.send(Event::Restarting(device.id.clone()));
                self.session = None;
                self.usb = None;
                return crate::mediatek_emmc::restart_install_system(&self.executor, &device)
                    .map_err(|e| Fail::Other(Error::new(e.code, format!("the install system running on the device serves another disk, and restarting it failed: {e}"))));
            }
            // No disk file on it as it runs: the flow takes the device
            // through a fresh start.
            Err(Fail::NoDiskInterface) => {
                self.send(Event::NoDiskInterface(device.id.clone()));
                self.session = None;
                self.usb = None;
                return Ok(());
            }
            other => other?,
        };
        if self.emmc {
            return self.inspect_emmc();
        }
        if info.phase == Phase::Ready {
            return match self.inspect() {
                // The device's own storage, which its kernel doesn't show:
                // nothing was written, and the flow asks where the system
                // goes instead. (A disk file that can't be read is a failure.)
                Err(Fail::Proto(Failure::Refused(refusal))) if refusal.code == "disk" && self.disk.is_none() => {
                    orchard_cache::note!("{} install: the storage can't be read: {}", stamp(), refusal.message);
                    let said = Event::StorageUnreadable { device: device.id.clone(), why: refusal.message };
                    self.said = Some(said.clone());
                    self.send(said);
                    Ok(())
                }
                other => other,
            };
        }
        self.report(info);
        Ok(())
    }

    /// 11.8f's size: the stick checked and its eMMC's size read over its USB
    /// network ([`crate::mediatek_emmc::size`]); the whole of it becomes the
    /// system's. Nothing is written.
    fn inspect_emmc(&mut self) -> std::result::Result<(), Fail> {
        let device = self.device.clone().ok_or(Fail::Other(Error::new(Code::NotFound, "no device")))?;
        match crate::mediatek_emmc::size(&self.executor, &device) {
            Ok(bytes) => {
                orchard_cache::note!("{} install: the whole eMMC, {:.1} GB", stamp(), bytes as f64 / 1e9);
                self.send_reading(emmc_layout(bytes));
            }
            // Not a stick this install knows, or it couldn't be read: the
            // check writes nothing, and the screen says so.
            Err(e) => {
                orchard_cache::note!("{} install: the stick's check: {e}", stamp());
                self.send(Event::InstallRefusedUntouched(e.to_string()));
            }
        }
        Ok(())
    }

    /// Install onto the whole eMMC from here ([`crate::mediatek_emmc::run`]):
    /// its steps go to the flow as 12.1's (the backup first, then the
    /// writing, then the finishing steps). A refusal before the first
    /// write says nothing was written.
    fn start_emmc(&mut self, account: &Account) {
        orchard_cache::note!("{} timing: install pressed (the whole eMMC)", stamp());
        let mut written = false;
        let result = self.approved().map_err(|_| Error::new(Code::Refused, NOT_APPROVED)).and_then(|()| self.run_emmc(account, &mut written));
        // The receiver's session is not used again: the stick restarts, or the install stopped.
        self.session = None;
        match result {
            Ok(()) => {
                self.done.store(true, Ordering::SeqCst);
                self.send(Event::InstallFinished { ok: true });
            }
            Err(e) if !written => {
                orchard_cache::note!("{} install: stopped before anything was written: {e}", stamp());
                self.send(Event::InstallRefusedUntouched(e.to_string()));
            }
            Err(e) => {
                orchard_cache::note!("{} install: {e}", stamp());
                self.send(Event::InstallRefused(e.to_string()));
            }
        }
    }

    /// [`Worker::start_emmc`]'s work; `written` is set once the stick is
    /// no longer as it was.
    fn run_emmc(&mut self, account: &Account, written: &mut bool) -> Result<()> {
        let device = self.device.clone().ok_or(Error::new(Code::NotFound, "no device"))?;
        // This install finishes the root with Orchard's program: a system
        // with its own, or with USB debugging, is refused before it starts.
        let release = self.executor.release_for(&device.board)?;
        if release.finishes_itself() || release.access == crate::release::Access::Adb {
            return Err(Error::new(Code::Unsupported, emmc_unsupported(&release.name)));
        }
        if !account_fits(&release, account) {
            return Err(Error::new(Code::Refused, ACCOUNT_NOT_THE_RELEASES));
        }
        let secrets = json!({"password": account.password, "pin": account.pin}).to_string().into_bytes();
        let (executor, events) = (self.executor.clone(), self.events.clone());
        // The plan's account, as any install's: SSH keys only when chosen.
        let mut plan_account = |release: &Release| -> Result<Option<Value>> {
            let mut plan = release.account.clone();
            if let Some(a) = plan.as_mut().filter(|a| a.is_object()) {
                a["ssh_keys"] = json!([]);
                self.ssh_access(a, account, &device).map_err(|f| Error::new(Code::Io, f.to_string()))?;
            }
            Ok(plan)
        };
        crate::mediatek_emmc::run(&executor, &device.clone(), &mut plan_account, Some(secrets), &mut |progress| {
            if let crate::mediatek_emmc::Progress::Said(line) = &progress {
                orchard_cache::note!("{} install: {line}", stamp());
            }
            *written |= matches!(progress, crate::mediatek_emmc::Progress::Writing(_));
            if let Some(event) = crate::mediatek_emmc::flow_event(&progress) {
                let _ = events.send(event);
            }
        })
    }

    /// The disk again, for a job that carries on (the flow already has it).
    fn inspect_quietly(&mut self) -> std::result::Result<(), Fail> {
        let value = self.session()?.inspect()?;
        let gpt = Gpt::from_inspect(&value)?;
        check_disk_file(&gpt, self.disk_file())?;
        self.gpt = Some(gpt);
        Ok(())
    }

    /// The disk file being served (`--disk`), if any.
    fn disk_file(&self) -> Option<&Path> {
        self.disk.as_ref().map(|(path, _)| path.as_path())
    }

    /// A session on the install system that `usb` is, checked to be `device`'s.
    fn connect(&mut self, usb: &orchard_usb::Device, device: Device) -> std::result::Result<orchard_usb::install::Info, Fail> {
        // The disk file first: the install system looks at its disk once the session asks.
        // macOS holds a device it hasn't seen before until its accessory
        // prompt is answered: wait for the Allow, then go on with the device
        // as it is listed once it is let through.
        let allowed;
        let usb = if usb.approval_pending {
            allowed = wait_for_approval(usb)?;
            &allowed
        } else {
            usb
        };
        // An install into a disk file on an install system running already
        // without the disk program's interface (one started for the stick's
        // own eMMC): the interface is added there, and the install goes on
        // with it as the device comes back on USB.
        let added;
        let usb = if self.executor.disk_file().is_some() && lacks_disk_interface(usb) {
            // Only where the install system lets this computer in as root
            // (the add-on's key, [`crate::mediatek_emmc::add_on_keys`]):
            // every other one has no way in while it runs, and is started
            // again with the disk program.
            if !crate::mediatek_emmc::lets_in(&self.executor, &device)? {
                orchard_cache::note!("{} install: the install system running on the device has no disk interface and lets nobody in to add it: a fresh start", stamp());
                return Err(Fail::NoDiskInterface);
            }
            added = add_disk_interface(&self.executor, usb, &device)?;
            &added
        } else {
            usb
        };
        self.attach_disk(usb, &device)?;
        self.receiver_failed = Arc::default();
        let arm32 = self.executor.is_arm(&device.board);
        // Remember the device before opening and asking for info so a timeout
        // or lost session on the first handshake can reopen it once instead of
        // silently returning.
        self.usb = Some(usb.clone());
        self.device = Some(device.clone());
        self.arm32 = arm32;
        #[cfg(test)]
        if let Some(hook) = self.connect_hook.as_mut() {
            return hook(usb, &device);
        }
        let mut session = Session::open_for(usb, arm32)?;
        let receiver_failed = self.receiver_failed.clone();
        let n42 = device.board == "n42";
        let events = self.events.clone();
        // A new session: done is this one's to say.
        self.done = Arc::default();
        let done = self.done.clone();
        self.finishing = Arc::default();
        let finishing = self.finishing.clone();
        // A release that names a ready file: once installed and started, the
        // system says when it is ready (not a disk file: that system doesn't start).
        let ready_from = match (self.disk.is_none(), self.executor.release_for(&device.board).ok().and_then(|r| r.ready)) {
            (true, Some(_)) => {
                let compatible = orchard_boards::catalog::Catalog::open(&self.executor.data()?).and_then(|c| c.board(&device.board)).map(|b| b.dt_compatible).unwrap_or_default();
                let names = std::iter::once(device.board.clone()).chain(compatible).collect::<Vec<_>>();
                Some((names, usb.identity.unit.clone(), self.events.clone()))
            }
            _ => None,
        };
        session.on_event(move |e| {
            let event = match e {
                proto::Event::Stream { written, bytes } if *bytes > 0 => {
                    Event::InstallProgress(((*written as f64 / *bytes as f64) * 100.0) as u8)
                }
                proto::Event::Step(step) => {
                    orchard_cache::note!("{} timing: finishing step {step}", stamp());
                    *finishing.lock().unwrap() = Some((Some(step.clone()), Instant::now()));
                    Event::InstallStep(step.clone())
                }
                proto::Event::Done(_) => {
                    orchard_cache::note!("{} timing: done", stamp());
                    done.store(true, Ordering::SeqCst);
                    *finishing.lock().unwrap() = None;
                    // A disk file goes on being served: the installed system
                    // starts from it now, as every install's does (orchard's
                    // install/run), until it shuts down and lets it go.
                    if let Some((board, unit, events)) = &ready_from {
                        crate::ready::watch(board.clone(), unit.clone(), events.clone());
                    }
                    Event::InstallFinished { ok: true }
                }
                proto::Event::Failed(f) => {
                    *finishing.lock().unwrap() = None;
                    receiver_failed.store(n42, Ordering::Release);
                    Event::InstallRefused(f.message.clone())
                }
                _ => return,
            };
            let _ = events.send(event);
        });
        let info = session.info()?;
        let compatible = orchard_boards::catalog::Catalog::open(&self.executor.data()?).and_then(|c| c.board(&device.board)).map(|b| b.dt_compatible).unwrap_or_default();
        if !same_install_system(&info, usb, &device.id.0, &device.board, &compatible) {
            return Err(Fail::Other(Error::new(
                Code::Format,
                format!(
                    "the install system answers for another device (it says protocol ECID {:?}, USB ECID {:?}, board {:?}; this is ECID {} board {})",
                    info.ecid, usb.identity.ecid, info.board, device.id.0, device.board
                ),
            )));
        }
        // A disk file is never this: the stick's eMMC is written only on the stick.
        self.emmc = crate::mediatek_emmc::applies(&self.executor, &device)?;
        self.session = Some(session);
        Ok(info)
    }

    /// An install into a disk file: names it (asking when the name is taken),
    /// makes it when new, and serves it to the install system, which attaches
    /// it as its disk. Once per install: a fresh session keeps the file.
    fn attach_disk(&mut self, usb: &orchard_usb::Device, device: &Device) -> std::result::Result<(), Fail> {
        let Some(choice) = self.executor.disk_file() else { return Ok(()) };
        if self.disk.is_some() {
            return Ok(());
        }
        let path = match self.disk_chosen.clone() {
            Some(path) => path,
            None => self.choose_disk(&choice, device)?,
        };
        orchard_cache::note!("install: into the disk file {}", path.display());
        self.send(Event::DiskFile(path.display().to_string()));
        let stop = Arc::new(AtomicBool::new(false));
        let (refused, said) = std::sync::mpsc::channel();
        crate::disk_file::serve(usb.clone(), path.clone(), stop.clone(), refused);
        self.disk = Some((path, stop.clone()));
        // An install system that serves another disk already (one an
        // earlier run gave it) refuses this one at once; its receiver
        // would wait on that disk for good.
        if let Ok(status) = said.recv_timeout(DISK_REFUSAL_WAIT) {
            stop.store(true, Ordering::SeqCst);
            self.disk = None;
            return Err(Fail::Restart(format!("{status:?}")));
        }
        Ok(())
    }

    /// The disk file's name (asking when it is taken), made when new.
    fn choose_disk(&mut self, choice: &crate::disk_file::DiskFile, device: &Device) -> std::result::Result<std::path::PathBuf, Fail> {
        let release = self.executor.release_for(&device.board)?;
        let mut path = choice.file.clone().unwrap_or_else(|| crate::disk_file::default_path(&release.name, &device.board));
        let mut fresh = !path.exists();
        if !fresh {
            let answer = match choice.clash {
                crate::disk_file::Clash::Ask => {
                    self.send(Event::DiskExists(path.display().to_string()));
                    let answers = choice.answers.as_ref().ok_or_else(|| Error::new(Code::InvalidInput, "no one to ask whether to replace the disk file"))?;
                    answers.lock().unwrap().recv().map_err(|_| Error::new(Code::InvalidInput, format!("{} exists, and nothing said whether to replace it", path.display())))?
                }
                clash => clash,
            };
            match answer {
                crate::disk_file::Clash::Another => {
                    path = crate::disk_file::another(&path);
                    fresh = true;
                }
                _ => fresh = true,
            }
        }
        if fresh {
            crate::disk_file::create(&path, crate::disk_file::size()).map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
        }
        self.disk_chosen = Some(path.clone());
        Ok(path)
    }

    /// Tells the flow where the install stands, by the device's phase (past
    /// ready).
    fn report(&mut self, info: orchard_usb::install::Info) {
        match info.phase {
            Phase::Ready => {}
            // The plan is written: with the account staged, the image is
            // streamed (again) from the start; without it, the flow asks for
            // it (an installer that stopped in between) or is still asking.
            Phase::Planned | Phase::StreamIncomplete => {
                if info.staged.iter().any(|f| f == SECRETS) {
                    self.send(Event::Reconnected { stream_incomplete: true });
                } else {
                    self.send(Event::AccountNeeded);
                }
            }
            Phase::Finishing => {
                self.finishing_starts();
                self.send(Event::Reconnected { stream_incomplete: false });
                self.send(Event::Streamed);
            }
            Phase::Done => {
                self.done.store(true, Ordering::SeqCst);
                self.send(Event::InstallFinished { ok: true });
            }
            Phase::Failed => {
                let why = info.error.map(|e| e.message).unwrap_or_else(|| "The install system stopped.".into());
                self.send(Event::InstallRefused(why));
            }
        }
    }

    /// A system that finishes itself needs a receiver that runs its
    /// program: said when the storage is read, before the account and the
    /// approval, and again at the plan.
    fn own_finish_known(&mut self, release: &Release) -> std::result::Result<(), Fail> {
        if release.finishes_itself() && !self.session()?.info()?.features.iter().any(|f| f == OWN_FINISH) {
            return Err(Fail::Other(Error::new(Code::Unsupported, OWN_FINISH_UNSUPPORTED)));
        }
        Ok(())
    }

    fn inspect(&mut self) -> std::result::Result<(), Fail> {
        if let Some(release) = self.device.clone().and_then(|device| self.executor.release_for(&device.board).ok()) {
            self.own_finish_known(&release)?;
        }
        let value = self.session()?.inspect()?;
        let gpt = Gpt::from_inspect(&value)?;
        check_disk_file(&gpt, self.disk_file())?;
        // A phone whose table stays: the system takes the partitions its
        // board data names, in place (not a disk file, which is Orchard's own).
        self.in_place = None;
        if self.disk.is_none() {
            if let Some(found) = self.in_place_data()? {
                let features = self.session()?.info()?.features;
                let has = |name: &str| features.iter().any(|f| f == name);
                if !has(IN_PLACE) || (found.data.boot_image.is_some() && !has(U_BOOT)) {
                    return Err(Fail::Other(Error::new(
                        Code::Unsupported,
                        IN_PLACE_UNSUPPORTED,
                    )));
                }
                let (root, boot) = install_plan::in_place_parts(&gpt, &found.data)?;
                let layout = in_place_layout(&gpt, &root, boot.as_ref());
                orchard_cache::note!(
                    "{} install: {}; the system takes {} (partition {}){}, the table stays",
                    stamp(),
                    describe_disk(&gpt, &layout),
                    root.name,
                    root.number,
                    boot.as_ref()
                        .map(|b| format!(
                            " and {} (partition {}) for its boot files",
                            b.name, b.number
                        ))
                        .unwrap_or_default()
                );
                self.in_place = Some(found);
                self.table = Some(gpt.clone());
                self.gpt = Some(gpt);
                self.send_reading(layout);
                return Ok(());
            }
        }
        // iPadOS erased: the flow sees the whole disk as room, and the plan
        // names what goes. Only a receiver that can carry that out gets it;
        // an older one would refuse the plan after the account is typed.
        self.table = Some(gpt.clone());
        // The whole disk only as approved: for this device, and only where
        // the table read here is what was named with its own system. Any
        // other table is reported as it is. Only a receiver that can carry
        // the erase out gets it; an older one would refuse the plan after
        // the account is typed.
        let (gpt, erase, whole) = self.derive(&gpt)?;
        if whole && !self.session()?.info()?.features.iter().any(|f| f == ERASE) {
            return Err(Fail::Other(Error::new(Code::Unsupported, WHOLE_DISK_UNSUPPORTED)));
        }
        let layout = flow_layout(&gpt);
        match whole {
            true => orchard_cache::note!("{} install: the whole disk, as approved; {} partitions would go: {}", stamp(), erase.len(), describe_disk(&gpt, &layout)),
            false => orchard_cache::note!("{} install: {}", stamp(), describe_disk(&gpt, &layout)),
        }
        self.gpt = Some(gpt);
        self.send_read(layout, whole);
        Ok(())
    }

    /// The board's `install.toml`, if its table stays, with its own kernel
    /// arguments.
    fn in_place_data(&self) -> std::result::Result<Option<InPlace>, Fail> {
        let Some(device) = self.device.as_ref() else {
            return Ok(None);
        };
        let catalog = orchard_boards::catalog::Catalog::open(&self.executor.data()?)?;
        let board = catalog.board(&device.board)?;
        let Some(data) = board.install_data()? else {
            return Ok(None);
        };
        let cmdline = board
            .android_boot()
            .ok()
            .map(|a| a.cmdline)
            .filter(|c| !c.trim().is_empty());
        let kernel_address = catalog.board_chip(&board)?.uboot.map(|u| u.kernel_address);
        Ok(Some(InPlace {
            data,
            cmdline,
            kernel_address,
        }))
    }

    /// Ahead of Install, while the account is typed: the downloads and the
    /// staged files (layer, firmware, kernel package). The plan waits for
    /// Install, which carries the account's choices (SSH keys).
    fn prepare(&mut self) -> std::result::Result<(), Fail> {
        // (An install picked up after a restart has no reading: its plan
        // is on the device, and nothing here writes one.)
        if self.read.is_some() {
            self.approved()?;
        }
        self.stage()
    }

    /// Writes the plan, with what the account chose, unless the device holds
    /// one already (an install picked up after a restart).
    fn write_plan(&mut self, account: &Account) -> std::result::Result<(), Fail> {
        if self.session()?.info()?.phase != Phase::Ready {
            return Ok(());
        }
        // Before anything is written: the flow approved exactly the reading
        // this plan is made from, for this device; and the table is still
        // the one that reading was made from.
        self.approved()?;
        let now = Gpt::from_inspect(&self.session()?.inspect()?)?;
        if self.table.as_ref() != Some(&now) {
            orchard_cache::note!("{} install: refused: the partition table changed since it was read", stamp());
            return Err(Fail::Other(Error::new(Code::Refused, NOT_APPROVED)));
        }
        // What goes is what the approval held right now says of the table
        // as it is right now, and the plan is made on that; it has to be
        // the very layout that was approved. (A table that stays, a
        // phone's, has nothing of this: its plan names its own partitions.)
        let erase = match self.in_place.is_some() {
            true => Vec::new(),
            false => {
                let (gpt, erase, _) = self.derive(&now)?;
                if !may_write(self.approval.as_ref(), self.device.as_ref(), Some(&flow_layout(&gpt))) {
                    orchard_cache::note!("{} install: refused: the approval is no longer the one this reading was made under", stamp());
                    return Err(Fail::Other(Error::new(Code::Refused, NOT_APPROVED)));
                }
                self.gpt = Some(gpt);
                erase
            }
        };
        let device = self.device.clone().ok_or(Fail::Other(Error::new(Code::NotFound, "no device")))?;
        let release = self.executor.release_for(&device.board)?;
        if !account_fits(&release, account) {
            orchard_cache::note!("{} install: refused: the account is not the release's (none: {}, the release's: {})", stamp(), account.none, release.no_account);
            return Err(Fail::Other(Error::new(Code::Refused, ACCOUNT_NOT_THE_RELEASES)));
        }
        // This computer's adb key, where USB debugging is the system's way
        // in and was chosen: read or made before the plan, so that a key
        // that can't be is said with nothing changed.
        let adb_key = match release.access == crate::release::Access::Adb && account.ssh {
            true => Some(crate::adb_key::here().map_err(|e| Fail::Other(Error::new(e.code, format!("{NO_ADB_KEY} ({e})"))))?),
            false => None,
        };
        let gpt = self.gpt.clone().ok_or(Fail::Other(Error::new(Code::NotFound, "no layout yet")))?;
        let platform = release
            .platform_for(&device.board)
            .ok_or_else(|| Error::new(Code::NotFound, format!("{} does not cover this board yet", release.name)))?
            .clone();
        let (firmware, private) = self.firmware(&device)?;
        let mixin = install_env::firmware_mixin_private(&device.board, &firmware, &private)?;
        let mixin_sha = sha256(&mixin);
        let map = std::fs::read(self.executor.download(&release.root_map)?).map_err(|e| Fail::Other(e.into()))?;
        let devicetree = self.executor.devicetree(&device.board)?;
        let mut plan = build_plan(&release, &gpt, &devicetree, &map, &platform.layer, (mixin.len() as u64, &mixin_sha), self.in_place.as_ref())?;
        // A system that finishes itself: only a receiver that runs its
        // program gets the plan; an older one would look for Python in it.
        if release.finishes_itself() {
            self.own_finish_known(&release)?;
            plan["finish"] = json!("own");
        }
        if !erase.is_empty() {
            plan["erase"] = json!(erase);
        }
        if let Some((pkg, _)) = &self.executor.kernel_package(&device.board)? {
            orchard_cache::note!("{} install: {} {} with kernel package {} {}", stamp(), release.name, release.version, pkg.name, pkg.version);
            plan["kernel_package"] = kernel_package_plan(pkg);
        }
        if let Some(a) = plan.get_mut("account").filter(|a| a.is_object() && release.access == crate::release::Access::Ssh) {
            self.ssh_access(a, account, &device)?;
        }
        // USB debugging, where that is the system's way in and it was
        // chosen: this computer's adb key, for the system's finishing program.
        if let Some(key) = adb_key {
            plan["usb_debugging"] = json!({"key": key});
        }
        // The started system says when it is ready (orchard's install step adds that to it).
        if let Some(ready) = release.ready.as_ref().filter(|_| self.disk.is_none()) {
            plan["ready"] = json!(ready);
        }
        // A disk file says which device and system it was made for (its boot partition, orchard/disk.json).
        if self.disk.is_some() {
            plan["disk_file"] = json!({"ecid": device.id.0, "board": device.board, "distribution": release.name});
        }
        // This computer's time zone (the install tools link /etc/localtime to it).
        if let Some(zone) = crate::timezone::here() {
            plan["timezone"] = json!(zone);
        }
        if self.disk.is_some() {
            let sector = gpt.disk.sector;
            let at = |k: &str| plan["root"][k].as_u64();
            self.file_root = at("start").zip(at("blocks")).map(|(start, blocks)| (start * sector, blocks * sector));
        }
        let t = std::time::Instant::now();
        let nodes = self.session()?.plan(&plan)?;
        orchard_cache::note!("{} timing: plan written in {:.1} s; partitions {nodes}", stamp(), t.elapsed().as_secs_f64());
        Ok(())
    }

    /// With SSH chosen: this computer's keys into the plan's account `a`,
    /// and this computer's way in afterwards (orchard shell, plain ssh).
    fn ssh_access(&mut self, a: &mut Value, account: &Account, device: &Device) -> std::result::Result<(), Fail> {
        if !account.ssh {
            return Ok(());
        }
        a["ssh_keys"] = json!(crate::ssh_keys::keys(self.executor.cache())?);
        // Who this computer signs in as afterwards (orchard shell).
        if let Some(user) = a.get("user").and_then(|u| u.as_str()) {
            // By the unit: the id the install environment says in
            // its USB serial, which the installed system says too;
            // else made from the serial number, where iBoot gave it
            // (recovery mode; DFU mode has none).
            let said = self.usb.as_ref().and_then(|usb| usb.identity.unit.clone());
            let unit = said.or_else(|| self.executor.serial_number(&device.id.0).map(|serial| crate::ssh_keys::unit(&serial)));
            crate::ssh_keys::installed(self.executor.cache(), user, unit.as_deref())?;
            // Plain ssh by the device's short name (iphone-6s),
            // kept for this unit through reinstalls.
            if let Some(unit) = unit.as_deref() {
                let name = crate::ssh_config::add(self.executor.cache(), unit, &device.name, user, true)?;
                self.send(Event::SshName(name));
            }
        }
        Ok(())
    }

    /// Puts the files the plan names that the device doesn't hold yet (its
    /// `staged` list): after the plan, and again before streaming, so an
    /// install picked up after a restart has them too.
    fn stage(&mut self) -> std::result::Result<(), Fail> {
        let device = self.device.clone().ok_or(Fail::Other(Error::new(Code::NotFound, "no device")))?;
        let release = self.executor.release_for(&device.board)?;
        let platform = release
            .platform_for(&device.board)
            .ok_or_else(|| Error::new(Code::NotFound, format!("{} does not cover this board yet", release.name)))?
            .clone();
        let staged = self.session()?.info()?.staged;
        let has = |name: &str| staged.iter().any(|f| f == name);
        if !has(LAYER) {
            let layer_path = self.executor.download(&platform.layer)?;
            let t = std::time::Instant::now();
            put_file(self.session()?, LAYER, &layer_path, platform.layer.bytes, &platform.layer.sha256)?;
            timed("put platform layer", platform.layer.bytes, t);
        }
        if !has(FIRMWARE) {
            let (firmware, private) = self.firmware(&device)?;
            let mixin = install_env::firmware_mixin_private(&device.board, &firmware, &private)?;
            let mixin_sha = sha256(&mixin);
            let t = std::time::Instant::now();
            self.session()?.put(FIRMWARE, mixin.len() as u64, &mixin_sha, &mut mixin.as_slice())?;
            timed("put firmware", mixin.len() as u64, t);
        }
        if let Some((pkg, path)) = self.executor.kernel_package(&device.board)? {
            if !has(&pkg.file) {
                let t = std::time::Instant::now();
                put_file(self.session()?, &pkg.file, &path, pkg.bytes, &pkg.sha256)?;
                timed("put kernel package", pkg.bytes, t);
            }
        }
        Ok(())
    }

    /// The firmware the system gets: the board's, built from its recipe, and
    /// the phone's own files where the recipe lists any, which are also
    /// named apart (the install system installs them root's alone).
    fn firmware(&mut self, device: &Device) -> std::result::Result<(Vec<(String, Vec<u8>)>, Vec<String>), Fail> {
        let mut files = firmware_files(&self.executor.firmware_for(&device.board)?)?;
        let unit = self.unit_files(&device.id.0, &device.board);
        let private: Vec<String> = unit.iter().map(|(dest, _)| dest.clone()).collect();
        files.retain(|(dest, _)| !private.contains(dest));
        files.extend(unit);
        files.sort();
        Ok((files, private))
    }

    /// The phone's own files, copied from iOS once per install. Whatever
    /// keeps them from being copied is logged, and the install goes on
    /// without them: the system then reads them from iOS when it starts,
    /// for as long as iOS is there.
    fn unit_files(&mut self, ecid: &str, board: &str) -> Vec<(String, Vec<u8>)> {
        if let Some((cached, files)) = &self.unit_files {
            if ecid == cached {
                return files.clone();
            }
        }
        let files = match self.copy_unit_files(board) {
            Ok(None) => Vec::new(),
            Ok(Some(copied)) => {
                if !copied.files.is_empty() {
                    let bytes: usize = copied.files.iter().map(|(_, data)| data.len()).sum();
                    orchard_cache::note!("{} install: copied this phone's own firmware from iOS: {} files, {bytes} bytes", stamp(), copied.files.len());
                }
                for (dir, why) in &copied.missing {
                    orchard_cache::note!("{} install: this phone's own firmware for {dir} was not copied from iOS: {why}", stamp());
                }
                copied.files
            }
            Err(e) => {
                orchard_cache::note!("{} install: this phone's own firmware was not copied from iOS: {e}", stamp());
                Vec::new()
            }
        };
        self.unit_files = Some((ecid.to_owned(), files.clone()));
        files
    }

    fn copy_unit_files(&mut self, board: &str) -> std::result::Result<Option<crate::unit_copy::Copied>, Fail> {
        let Some(unit) = self.executor.unit_firmware(board)? else { return Ok(None) };
        if self.disk.is_some() {
            // The install system's disk is the file; iOS stays as it is.
            return Ok(None);
        }
        let info = self.session()?.info()?;
        if info.phase != Phase::Ready {
            return Err(Fail::Other(Error::new(Code::InvalidInput, "the plan is written already, and iOS may be erased")));
        }
        if !info.features.iter().any(|f| f == proto::READ) {
            return Err(Fail::Other(Error::new(Code::Unsupported, "this system's install tools can't read iOS's volumes")));
        }
        // The disk as it is, iOS included, also when the plan will erase it.
        let layout = Gpt::from_inspect(&self.session()?.inspect()?)?;
        let session = self.session()?;
        let mut read = |number: u64, offset: u64, bytes: usize| {
            session.read(number, offset, bytes).map_err(|e| Error::new(Code::Io, e.to_string()))
        };
        Ok(Some(crate::unit_copy::copy(&layout, &unit, &mut read)?))
    }

    fn start(&mut self, account: &Account) -> std::result::Result<(), Fail> {
        orchard_cache::note!("{} timing: install pressed", stamp());
        self.write_plan(account)?;
        // Anything the plan needs that isn't on the device yet (a resumed install).
        self.stage()?;
        // The secrets likewise: after a cut-off stream the device holds them
        // (it starts no stream without them) and takes no Put any more, only
        // the stream again from its start.
        if !self.session()?.info()?.staged.iter().any(|f| f == SECRETS) {
            let secrets = json!({"password": account.password, "pin": account.pin}).to_string().into_bytes();
            let sha = sha256(&secrets);
            self.session()?.put(SECRETS, secrets.len() as u64, &sha, &mut secrets.as_slice())?;
        }
        // Into a disk file: the root goes into the file from here, not
        // through the device and back over the cable (docs/install-protocol.md, Prewritten).
        let prewrite = self.disk.is_some() && self.file_root.is_some() && self.session()?.info()?.features.iter().any(|f| f == "prewritten");
        match prewrite {
            true => self.prewrite(),
            false => self.stream(),
        }
    }

    /// Writes the release's root image into the disk file, at the root
    /// partition the plan made, checking it against the release as it goes;
    /// then the device finishes the install.
    fn prewrite(&mut self) -> std::result::Result<(), Fail> {
        use orchard_inapp::image::{restore, FileRegion, Map};
        let board = self.device.as_ref().map(|d| d.board.clone()).unwrap_or_default();
        let release = self.executor.release_for(&board)?;
        let root = self.executor.download(&release.root)?;
        let map = std::fs::read(self.executor.download(&release.root_map)?).map_err(|e| Fail::Other(e.into()))?;
        let map = Map::parse(&map)?;
        let (path, _) = self.disk.clone().ok_or(Fail::Other(Error::new(Code::NotFound, "no disk file")))?;
        let (offset, length) = self.file_root.ok_or(Fail::Other(Error::new(Code::NotFound, "no root partition planned")))?;
        let region = FileRegion::open(&path, offset, length)?;
        let t = std::time::Instant::now();
        orchard_cache::note!("{} timing: root written into the disk file from here", stamp());
        let total = map.restored_bytes().max(1);
        let events = self.events.clone();
        let last = std::cell::Cell::new(0u8);
        restore(&root, release.root.bytes, &release.root.sha256, &map, &region, &|done| {
            let percent = (done * 100 / total) as u8;
            if percent != last.get() {
                last.set(percent);
                let _ = events.send(Event::InstallProgress(percent));
            }
        })?;
        timed("write root image into the disk file", release.root.bytes, t);
        self.session()?.prewritten(release.root.bytes, &release.root.sha256)?;
        self.finishing_starts();
        self.send(Event::Streamed);
        Ok(())
    }

    fn stream(&mut self) -> std::result::Result<(), Fail> {
        let board = self.device.as_ref().map(|d| d.board.clone()).unwrap_or_default();
        let release = self.executor.release_for(&board)?;
        let root = self.executor.download(&release.root)?;
        let mut file = std::fs::File::open(&root).map_err(|e| Fail::Other(e.into()))?;
        let t = std::time::Instant::now();
        orchard_cache::note!("{} timing: stream starts", stamp());
        let answer = self.session()?.stream(release.root.bytes, &release.root.sha256, &mut file)?;
        timed("stream root image (verified on the device)", release.root.bytes, t);
        if let Some(writer) = answer.get("writer") {
            orchard_cache::note!("{} timing: {}", stamp(), writer_timing(writer));
        }
        self.finishing_starts();
        self.send(Event::Streamed);
        Ok(())
    }
}

/// The plan for this device: the installer's target, the release's image,
/// layer and entry, the firmware mixin and the account without its secrets.
fn build_plan(
    release: &Release,
    gpt: &Gpt,
    devicetree: &str,
    map: &[u8],
    layer: &crate::release::Receipt,
    (firmware_bytes, firmware_sha): (u64, &str),
    in_place: Option<&InPlace>,
) -> Result<Value> {
    let map: Value = serde_json::from_slice(map).map_err(|_| Error::new(Code::Format, "the root map is not JSON"))?;
    let image = json!({
        "bytes": release.root.bytes,
        "sha256": release.root.sha256,
        "expanded_bytes": release.root.expanded_bytes,
        // root.map.json as it is; the device makes orchard-write's map.
        "map": map,
    });
    let layer_json = json!({
        "path": format!("{STAGING}/{LAYER}"),
        "bytes": layer.bytes,
        "sha256": layer.sha256,
        "expanded_bytes": layer.expanded_bytes,
    });
    let firmware = json!({"path": format!("{STAGING}/{FIRMWARE}"), "bytes": firmware_bytes, "sha256": firmware_sha});
    let mut entry = install_plan::entry(&release.name, release.cmdline.as_deref(), &format!("{devicetree}.dtb"));
    let account = release.account.clone().map(|mut a| {
        a["ssh_keys"] = json!([]);
        a
    });
    let sizes = Sizes {
        image_expanded: release.root.expanded_bytes.unwrap_or(0),
        layer_expanded: layer.expanded_bytes.unwrap_or(0),
        minimum_bytes: release.root_floor(),
    };
    if let Some(in_place) = in_place {
        if let Some(cmdline) = &in_place.cmdline {
            let options = entry["options"].as_str().unwrap_or_default().to_owned();
            entry["options"] = json!(format!("{options} {}", cmdline.trim()));
        }
        if in_place.data.boot_image.is_some() {
            let kernel = in_place.kernel_address.ok_or_else(|| {
                Error::new(Code::Format, "the board's chip has no U-Boot data")
            })?;
            entry["boot_image"] = json!({"kernel": kernel});
        }
        return install_plan::in_place_plan(gpt, &in_place.data, sizes, image, layer_json, entry, Some(firmware), account, &mut uuid4);
    }
    // The least root the release states (its minimum_bytes), or 10 GB in all.
    let target = install_plan::choose(gpt, release.root_floor())?;
    install_plan::plan(gpt, &target, sizes, image, layer_json, entry, Some(firmware), account, &mut uuid4)
}

fn put_file(session: &mut Session, name: &str, path: &Path, bytes: u64, sha: &str) -> std::result::Result<(), Fail> {
    let mut file = std::fs::File::open(path).map_err(|e| Fail::Other(e.into()))?;
    session.put(name, bytes, sha, &mut file).map_err(Fail::Proto)
}

/// The built firmware outputs below `dir`, as (destination, bytes).
pub(crate) fn firmware_files_of(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    firmware_files(dir)
}

fn firmware_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    let root = dir.join("lib/firmware");
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(dir) {
                out.push((rel.to_string_lossy().replace('\\', "/"), std::fs::read(&path)?));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A random version-4 UUID.
pub(crate) fn uuid4() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system randomness");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// How long the installer waits for someone to click Allow on macOS's
/// accessory prompt for the install system.
const APPROVAL_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// Waits until macOS lets the held device at `usb`'s location through, and
/// returns it as it is listed then.
/// How long an install system takes to come back on USB with the disk
/// program's interface added ([`add_disk_interface`]).
const DISK_INTERFACE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// [`crate::mediatek_emmc::add_disk_interface`] on the install system that
/// `usb` is, then the device as it comes back with the interface. A moment
/// more before going on: the driver sees it leave and come back first, so
/// what this session reports finds the flow at the device again.
/// How long an install system that just showed up is looked at for its
/// disk interface before it is taken to have none: its descriptors are
/// read as the device appears, and can be read before they are whole.
const DISK_INTERFACE_LOOK: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether the install system on `usb` has no interface for a disk file:
/// looked at for a short while, and only a look that reads its interfaces
/// and finds none each time says so.
fn lacks_disk_interface(usb: &orchard_usb::Device) -> bool {
    let start = std::time::Instant::now();
    loop {
        match orchard_usb::disk::has_interface(usb) {
            Ok(true) => return false,
            Ok(false) if start.elapsed() >= DISK_INTERFACE_LOOK => return true,
            // It can't be looked at (gone, or not this run's to open): as
            // before, the session's own open says why.
            Err(_) if start.elapsed() >= DISK_INTERFACE_LOOK => return false,
            _ => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
}

fn add_disk_interface(executor: &Executor, usb: &orchard_usb::Device, device: &Device) -> std::result::Result<orchard_usb::Device, Fail> {
    orchard_cache::note!("{} install: the install system running on the device has no disk interface: adding it", stamp());
    crate::mediatek_emmc::add_disk_interface(executor, device)
        .map_err(|e| Error::new(e.code, format!("the install system running on the device has no disk interface, and adding it failed: {e}")))?;
    let start = std::time::Instant::now();
    while start.elapsed() < DISK_INTERFACE_WAIT {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let Ok(devices) = orchard_usb::list() else { continue };
        let Some(back) = devices.into_iter().find(|d| d.location == usb.location && d.identity.ecid == usb.identity.ecid) else { continue };
        let back = if back.approval_pending { wait_for_approval(&back)? } else { back };
        if orchard_usb::disk::has_interface(&back).unwrap_or(false) {
            orchard_cache::note!("{} install: the disk interface is up", stamp());
            std::thread::sleep(std::time::Duration::from_secs(2));
            return Ok(back);
        }
    }
    Err(Fail::Other(Error::new(Code::Timeout, format!("the install system did not come back with its disk interface within {} s", DISK_INTERFACE_WAIT.as_secs()))))
}

fn wait_for_approval(usb: &orchard_usb::Device) -> std::result::Result<orchard_usb::Device, Fail> {
    eprintln!("Click Allow on this Mac's prompt for \"{}\": it holds the device until then.", usb.product.as_deref().unwrap_or("Orchard Install"));
    orchard_cache::note!("{} install: this Mac holds the install system back until Allow is clicked", stamp());
    let ended = approval(usb);
    match &ended {
        Ok(_) => orchard_cache::note!("{} install: allowed", stamp()),
        Err(e) => orchard_cache::note!("{} install: not allowed: {e}", stamp()),
    }
    ended
}

fn approval(usb: &orchard_usb::Device) -> std::result::Result<orchard_usb::Device, Fail> {
    let start = std::time::Instant::now();
    while start.elapsed() < APPROVAL_WAIT {
        if let Ok(devices) = orchard_usb::list() {
            match devices.into_iter().find(|d| d.location == usb.location) {
                Some(d) if !d.approval_pending => return Ok(d),
                Some(_) => {}
                None => return Err(Fail::Other(Error::new(Code::NotFound, "the install system left USB while this Mac held it back"))),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(Fail::Other(
        Error::new(Code::Usb, "this Mac kept holding back the device's install system: its accessory prompt was not answered")
            .hint("click Allow on the macOS prompt for \"Orchard Install\" (unplug and plug the cable in again to see it again)"),
    ))
}

enum Fail {
    Proto(Failure),
    Other(Error),
    /// The running install system can't serve this install (it has another
    /// disk): restart it ([`Worker::open`]).
    Restart(String),
    /// The running install system has no interface for a disk file and
    /// lets nobody in to add one: only a fresh start brings it.
    NoDiskInterface,
}

/// How long a device's disk program takes to refuse a disk it can't take:
/// it answers the first Hello at once (0.8 s in 2026-12-23-170146-cli-tank.log).
const DISK_REFUSAL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

impl From<Failure> for Fail {
    fn from(f: Failure) -> Fail {
        Fail::Proto(f)
    }
}

impl From<Error> for Fail {
    fn from(e: Error) -> Fail {
        Fail::Other(e)
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Proto(e) => e.fmt(f),
            Fail::Other(e) => e.fmt(f),
            Fail::Restart(why) => write!(f, "the install system running on the device has another disk ({why})"),
            Fail::NoDiskInterface => write!(f, "the install system running on the device has no disk interface"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 32-bit device's disk with Linux partitions of these kinds and GiB
    /// after iOS's two.
    fn lwvm_disk(ours: &[(&str, u64)], free: u64) -> Gpt {
        let header = include_bytes!("../../boards/src/testdata-lwvm-shrunk.bin");
        let known = orchard_formats::lwvm::parse(header, header, None).unwrap();
        let kernel: Vec<Value> = known.partitions.iter().map(|p| json!({"number": p.number, "start": p.extents[0].physical / 512, "sectors": p.bytes / 512, "fs": null, "fs_uuid": null, "label": null})).collect();
        let mut gpt = Gpt::from_inspect(&json!({
            "disk": {"path": "/dev/applesftl0", "sector": 4096, "bytes": known.media_bytes, "table": "lwvm", "table_sha256": "t",
                     "chunk_bytes": known.chunk_bytes, "header": header.iter().map(|b| format!("{b:02x}")).collect::<String>()},
            "kernel": kernel,
        }))
        .unwrap();
        let mut start = gpt.free[0].start;
        for (kind, gb) in ours {
            let last = gpt.partitions.last().unwrap().clone();
            let blocks = (gb << 30) / 4096;
            gpt.partitions.push(install_plan::Partition { number: last.number + 1, kind: (*kind).into(), attributes: 0, start, blocks, scattered: false, ..last });
            start += blocks;
        }
        gpt.free[0].start = start;
        gpt.free[0].blocks = (free << 30) / 4096;
        gpt.free.retain(|f| f.blocks > 0);
        gpt
    }

    #[test]
    fn a_32_bit_disk_says_which_partition_goes() {
        let boot = install_plan::LWVM_BOOT_BYTES;
        // Only room: nothing is erased, and the boot partition comes out of it.
        let layout = flow_layout(&lwvm_disk(&[], 6));
        assert_eq!(layout.goes, Some(orchard_flow::Goes { bytes: (6 << 30) - boot, replaces: None, boot: None }));
        assert!(layout.erased().is_empty());
        // A system and its boot partition: that one goes, this one is used on.
        let layout = flow_layout(&lwvm_disk(&[(install_plan::LINUX_DATA, 5), (XBOOTLDR, 1)], 0));
        assert_eq!(layout.goes, Some(orchard_flow::Goes { bytes: 5 << 30, replaces: Some(0), boot: Some(1) }));
        assert_eq!(layout.erased().len(), 1);
        // One Linux partition over all of it gives a part to the new boot.
        let layout = flow_layout(&lwvm_disk(&[(install_plan::LINUX_DATA, 6)], 0));
        assert_eq!(layout.goes, Some(orchard_flow::Goes { bytes: (6 << 30) - boot, replaces: Some(0), boot: None }));
    }

    #[test]
    fn the_plan_names_the_staged_kernel_package() {
        let pkg = crate::kernel_package::Package {
            name: "linux-orchard-dev-generic-armv7".into(),
            base: "pacman".into(),
            file: "linux-orchard-dev-generic-armv7-20261228.1108-1-armv7h.pkg.tar.zst".into(),
            version: "20261228.1108-1".into(),
            sha256: "ab".into(),
            bytes: 7,
            url: "https://example.invalid/x".into(),
        };
        assert_eq!(
            kernel_package_plan(&pkg),
            json!({"path": "/run/orchard/linux-orchard-dev-generic-armv7-20261228.1108-1-armv7h.pkg.tar.zst",
                   "base": "pacman", "bytes": 7, "sha256": "ab", "version": "20261228.1108-1"})
        );
    }

    #[test]
    fn the_device_writers_result_becomes_one_log_line() {
        let writer = json!({"bytes": 1175906970u64, "compared_bytes": 0, "skipped_bytes": 0,
                            "written_bytes": 4358250496u64, "read_ops": 0, "write_ops": 1040, "flushes": 260,
                            "total_s": 139.5, "read_s": 0.0, "write_s": 80.25, "flush_s": 40.0});
        assert_eq!(writer_timing(&writer),
                   "device write: 139.5 s in all, reading 0.0 s, writing 80.2 s, flushing 40.0 s; \
                    0.0 MB compared, 0.0 MB skipped, 4358.3 MB written");
    }

    fn install_usb(location: &str, ecid: &str) -> orchard_usb::Device {
        orchard_usb::Device {
            mode: orchard_usb::Mode::Linux,
            system: Some(orchard_usb::System::Install),
            location: location.into(),
            address: 7,
            product: None,
            identity: orchard_usb::Identity { ecid: Some(ecid.into()), board: Some("p105".into()), ..Default::default() },
            approval_pending: false,
        }
    }

    #[test]
    fn a_duplicate_attached_enumeration_keeps_the_open_session() {
        let current = install_usb("port-1", "1a2b");
        assert!(same_enumeration(&current, &current.clone()));

        let mut changed = current.clone();
        changed.location = "port-2".into();
        assert!(!same_enumeration(&current, &changed));
        changed = current.clone();
        changed.address = 8;
        assert!(!same_enumeration(&current, &changed));
        changed = current.clone();
        changed.system = Some(orchard_usb::System::Ram);
        assert!(!same_enumeration(&current, &changed));
        changed = current.clone();
        changed.identity.ecid = Some("3c4d".into());
        assert!(!same_enumeration(&current, &changed));
    }

    #[test]
    fn idle_keepalive_is_only_for_32_bit_boards() {
        assert_eq!(idle_keepalive(true, false), Some(ARM32_KEEPALIVE));
        assert_eq!(idle_keepalive(false, false), None);
    }

    #[test]
    fn a_finishing_device_is_judged_by_its_heartbeats_and_its_step() {
        let short = Duration::from_secs(1);
        assert_eq!(watch(short, short, short), Watch::Fine);
        assert_eq!(watch(short, short, FINISH_NOTE_EVERY), Watch::Note);
        assert_eq!(watch(proto::SILENCE, short, short), Watch::Silent);
        // Silence is the stronger finding: the step's time says nothing then.
        assert_eq!(watch(proto::SILENCE, FINISH_STEP_LIMIT, short), Watch::Silent);
        assert_eq!(watch(short, FINISH_STEP_LIMIT, short), Watch::TooLong);
    }

    fn finishing_in(worker: &Worker, step: &str, for_: Duration) {
        *worker.finishing.lock().unwrap() = Some((Some(step.into()), Instant::now() - for_));
    }

    /// orchard#1141: the iPhone 6 sent nothing more once its finishing
    /// step firmware started, and the installer waited 25 minutes. Silent
    /// after one fresh session already, the install says it stopped answering.
    #[test]
    fn a_device_silent_in_a_finishing_step_is_reported() {
        let (mut worker, rx, _cache) = worker(false);
        worker.silence_retried = true;
        finishing_in(&worker, "firmware", Duration::from_secs(70));
        worker.watch_finishing(proto::SILENCE);
        match rx.try_recv() {
            Ok(Event::InstallRefused(why)) => {
                assert!(why.contains("stopped answering") && why.contains("firmware"), "{why}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// The first silence gets one fresh session, as a request's timeout does.
    #[test]
    fn the_first_silence_in_a_finishing_step_tries_a_fresh_session() {
        let (mut worker, rx, _cache) = worker(false);
        finishing_in(&worker, "firmware", Duration::from_secs(70));
        worker.watch_finishing(proto::SILENCE);
        assert!(worker.silence_retried);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_step_that_does_not_end_while_heartbeats_come_is_reported_once() {
        let (mut worker, rx, _cache) = worker(false);
        finishing_in(&worker, "kernel", FINISH_STEP_LIMIT);
        worker.watch_finishing(Duration::from_secs(1));
        match rx.try_recv() {
            Ok(Event::InstallRefused(why)) => assert!(why.contains("kernel") && why.contains("30 minutes"), "{why}"),
            other => panic!("{other:?}"),
        }
        worker.watch_finishing(Duration::from_secs(1));
        assert!(rx.try_recv().is_err(), "reported once");
    }

    #[test]
    fn a_finishing_device_that_is_heard_is_left_to_finish() {
        let (mut worker, rx, _cache) = worker(false);
        finishing_in(&worker, "kernel", Duration::from_secs(300));
        for _ in 0..3 {
            worker.watch_finishing(Duration::from_secs(1));
        }
        assert!(rx.try_recv().is_err());
        assert!(worker.finish_noted.is_some(), "the run log says where it stands");
        assert!(worker.finishing.lock().unwrap().is_some());
    }

    #[test]
    fn no_keepalive_after_done() {
        assert_eq!(idle_keepalive(true, true), None);
        assert_eq!(idle_keepalive(false, true), None);
    }

    /// The Fire TV Stick's install with orchard's data as it is: no Amazon
    /// update known for its LK yet, so it stops before the stick is
    /// touched, and the flow hears that nothing was written (12.1 showed
    /// the backup's start).
    #[test]
    fn a_whole_emmc_install_without_a_known_amazon_update_writes_nothing_and_says_so() {
        let Ok(data) = std::env::var("ORCHARD_TEST_DATA") else {
            eprintln!("ORCHARD_TEST_DATA is not set; no orchard checkout to read");
            return;
        };
        let (mut worker, rx, cache) = worker(false);
        worker.executor = Executor::new(Some(Path::new(&data)), cache.path(), worker.events.clone());
        worker.emmc = true;
        worker.device = Some(Device {
            id: orchard_flow::DeviceId("5a1e".into()),
            board: "tank".into(),
            name: "Fire TV Stick (2nd generation)".into(),
            model: orchard_flow::Model::FireTvStick,
            sequence: orchard_flow::Sequence::Cable,
            support: orchard_flow::Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: orchard_flow::Routes::default(),
            arm: true,
            a11: false,
            passcode: None,
            whole_device: true,
        });
        // orchard's data before the stick's emmc.toml: nothing to read yet.
        let Ok(emmc) = orchard_boards::catalog::Catalog::open(Path::new(&data)).unwrap().board("tank").unwrap().emmc() else {
            eprintln!("orchard's data has no emmc.toml for tank yet");
            return;
        };
        // A system to install, and its account.
        worker.executor.set_release_arm(Release { base: "pacman".into(), no_account: false, access: crate::release::Access::Ssh, ..crate::demo::release("", true) });
        let word = |text: &str| text.to_owned();
        let account = Account { username: word("tablet"), password: word("correct horse 9"), password_again: word("correct horse 9"), pin: word("246813"), pin_again: word("246813"), pin_asked: true, ..Account::default() };
        // Read, but not approved: refused before the backup starts.
        let layout = emmc_layout(7_818_182_656);
        worker.send_reading(layout.clone());
        rx.try_iter().for_each(drop);
        worker.start_emmc(&account);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Event::InstallRefusedUntouched(NOT_APPROVED.into())]);
        // Approved as it was read.
        worker.approval = worker.device.as_ref().map(|device| Approval { device: device.id.clone(), whole: None, place: Some(layout) });
        worker.start_emmc(&account);
        let events: Vec<Event> = rx.try_iter().collect();
        assert_eq!(events.first(), Some(&Event::BackupProgress(0)), "{events:?}");
        assert!(matches!(events.last(), Some(Event::InstallRefusedUntouched(_))), "{events:?}");
        if emmc.chain.is_empty() {
            assert_eq!(events.last(), Some(&Event::InstallRefusedUntouched(crate::mediatek_emmc::NO_AMAZON_UPDATE.into())));
        }
        assert!(!events.iter().any(|e| matches!(e, Event::InstallProgress(_) | Event::InstallFinished { .. })), "{events:?}");
        assert!(worker.session.is_none() && !worker.done());
    }

    #[test]
    fn a_whole_emmc_is_all_the_systems() {
        let layout = emmc_layout(7_818_182_656);
        assert_eq!((layout.total_gb, layout.ipados_gb, layout.outside_bytes), (8, 0, 7_818_182_656));
        assert!(layout.outside.is_empty());
    }

    fn worker(done: bool) -> (Worker, Receiver<Event>, tempfile::TempDir) {
        let cache = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let executor = Executor::new(None, cache.path(), tx.clone());
        let worker = Worker {
            executor,
            events: tx,
            usb: None,
            session: None,
            receiver_failed: Arc::default(),
            device: None,
            arm32: true,
            gpt: None,
            file_root: None,
            approval: None,
            read: None,
            said: None,
            table: None,
            protocol_retried: false,
            silence_retried: false,
            lost_to: None,
            current: None,
            disk: None,
            disk_chosen: None,
            done: Arc::new(AtomicBool::new(done)),
            finishing: Arc::default(),
            finish_noted: None,
            unit_files: None,
            emmc: false,
            in_place: None,
            connect_hook: None,
        };
        (worker, rx, cache)
    }

    /// The phone's own files are copied once per phone: the staged
    /// firmware and the plan's hash of it carry the same ones, and another
    /// phone gets its own.
    #[test]
    fn the_phones_own_files_are_copied_once_per_phone() {
        let (mut worker, _rx, cache) = worker(false);
        // Board data that has no such board: nothing is fetched.
        worker.executor = Executor::new(Some(cache.path()), cache.path(), worker.events.clone());
        let ticket = vec![("lib/firmware/apple/mav10/bbticket.der".to_owned(), b"ticket".to_vec())];
        worker.unit_files = Some(("1a2b".into(), ticket.clone()));
        assert_eq!(worker.unit_files("1a2b", "n69u"), ticket);
        // Another phone: nothing to read it with here (no such board, no
        // install system), so it goes on without, and says why in the log.
        assert!(worker.unit_files("3c4d", "n69u").is_empty());
        assert_eq!(worker.unit_files.as_ref().map(|(ecid, files)| (ecid.as_str(), files.len())), Some(("3c4d", 0)));
    }

    /// The iPhone 5's keep-alive after done, as the device restarted into
    /// iOS: IOKit's 0xe00002ed (not responding) arrives as Other.
    fn not_responding() -> Fail {
        Fail::Proto(Failure::Usb(orchard_usb::Error { action: "info", kind: orchard_usb::Kind::Other, detail: "unknown (error 0xe00002ed)".into() }))
    }

    #[test]
    fn a_failure_after_done_is_not_reported() {
        let (mut worker, events, _cache) = worker(true);
        worker.report_failure(not_responding());
        assert!(events.try_recv().is_err(), "the install succeeded; nothing is refused");
    }

    #[test]
    fn a_failure_before_done_is_still_reported() {
        let (mut worker, events, _cache) = worker(false);
        worker.report_failure(not_responding());
        assert!(matches!(events.try_recv(), Ok(Event::InstallRefused(why)) if why.contains("0xe00002ed")));
    }

    fn test_device() -> Device {
        Device {
            id: orchard_flow::DeviceId("1a2b".into()),
            board: "j420".into(),
            name: "iPad Pro".into(),
            model: orchard_flow::Model::IpadNoHome,
            sequence: orchard_flow::Sequence::VolumeSequence,
            support: orchard_flow::Support::Supported,
            os: orchard_flow::OsVersion::Unknown,
            routes: orchard_flow::Routes::default(),
            arm: false,
            a11: false,
            passcode: None,
            whole_device: false,
        }
    }

    fn info_timeout() -> Fail {
        Fail::Proto(Failure::Usb(orchard_usb::Error {
            action: "info",
            kind: orchard_usb::Kind::Timeout,
            detail: "the install system went silent".into(),
        }))
    }

    /// A device back on USB as it was keeps its session, and what that
    /// session read is said again, until something is approved on it.
    #[test]
    fn a_device_back_as_it_was_has_its_reading_said_again() {
        let (mut worker, events, _cache) = worker(false);
        worker.device = Some(test_device());
        worker.say_again();
        assert!(events.try_recv().is_err(), "nothing was read yet");
        worker.send_reading(emmc_layout(8 << 30));
        let first = events.try_recv().unwrap();
        assert!(matches!(&first, Event::EnvRead { .. }), "{first:?}");
        worker.say_again();
        assert_eq!(events.try_recv().unwrap(), first);
        worker.approval = Some(Approval { device: test_device().id, whole: None, place: None });
        worker.say_again();
        assert!(events.try_recv().is_err(), "an approval is for the reading it was given on");
    }

    #[test]
    fn a_timeout_on_the_first_info_retries_once_and_reports_if_still_silent() {
        let (mut worker, events, cache) = worker(false);
        worker.executor = Executor::new(Some(cache.path()), cache.path(), worker.events.clone());
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = attempts.clone();
        worker.connect_hook = Some(Box::new(move |_, _| {
            seen.fetch_add(1, Ordering::SeqCst);
            Err(info_timeout())
        }));
        let usb = install_usb("port-1", "1a2b");
        if let Err(e) = worker.open(&usb, test_device()) {
            worker.report_failure(e);
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "first info timeout should reopen once");
        assert!(worker.silence_retried);
        assert!(matches!(
            events.try_recv(),
            Ok(Event::InstallRefused(why)) if why.contains("stopped answering") && why.contains("went silent")
        ));
    }

    #[test]
    fn a_timeout_on_the_first_info_recovers_when_the_retry_answers() {
        let (mut worker, events, cache) = worker(false);
        worker.executor = Executor::new(Some(cache.path()), cache.path(), worker.events.clone());
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = attempts.clone();
        worker.connect_hook = Some(Box::new(move |_, _| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(info_timeout());
            }
            Ok(proto::Info {
                protocol: 1,
                ecid: Some("1a2b".into()),
                board: "j420".into(),
                boot_id: "boot-1".into(),
                phase: Phase::Planned,
                staged: Vec::new(),
                stream: None,
                record: None,
                error: None,
                features: Vec::new(),
            })
        }));
        let usb = install_usb("port-1", "1a2b");
        if let Err(e) = worker.open(&usb, test_device()) {
            worker.report_failure(e);
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(worker.lost_to.is_none());
        assert_eq!(events.try_recv(), Ok(Event::AccountNeeded));
    }

    #[test]
    fn only_the_same_ecid_running_ios_ends_the_wait() {
        use orchard_flow::DeviceId;
        use orchard_usb::{Identity, Mode};
        let udid = "0123456789abcdef0123456789abcdef01234567";
        let phone = orchard_usb::Device {
            approval_pending: false,
            mode: Mode::Normal, identity: Identity::from_udid(udid), location: "usb-1".into(), address: 0, product: None, system: None,
        };
        let mut watcher = crate::Watcher::default();
        let target = DeviceId("123".into());
        let listing = std::slice::from_ref(&phone);
        assert!(!back_in_ios(&watcher, listing, &target));
        watcher.learn(udid, crate::lockdown::Answers { ecid: Some("456".into()), ..Default::default() });
        assert!(!back_in_ios(&watcher, listing, &target));
        watcher.learn(udid, crate::lockdown::Answers { ecid: Some("000123".into()), ..Default::default() });
        assert!(back_in_ios(&watcher, listing, &target));
        assert!(!back_in_ios(&watcher, &[orchard_usb::Device { mode: Mode::Recovery, ..phone }], &target));
    }

    /// What the worker erases is what the approval it holds at that moment
    /// says of the table as it is; it keeps no list of its own. Approved:
    /// all room, and the plan names what goes. Withdrawn, changed, or for
    /// another device: the table as it is, and nothing goes.
    #[test]
    fn what_goes_is_derived_from_the_approval_held_at_that_moment() {
        use orchard_flow::agreed::{Approval, Whole};
        let gpt = Gpt::from_inspect(&json!({
            "disk": {"path": "/dev/nvme0n1", "sector": 4096, "bytes": 128_000_000_000u64, "table_sha256": "t"},
            "partitions": [
                {"number": 1, "start": 6, "blocks": 15_625_000, "type": "7c3457ef-0000-11aa-aa11-00306543ecac", "partuuid": "a", "fs": "apfs", "fs_uuid": null, "label": null},
                {"number": 2, "start": 15_625_006, "blocks": 244_140, "name": "BOOT", "type": XBOOTLDR, "partuuid": "b", "fs": "vfat", "fs_uuid": "1A2B-3C4D", "label": "NO NAME"},
                {"number": 3, "start": 15_869_146, "blocks": 15_380_854, "name": "omarchy-a", "type": install_plan::ROOT_ARM64, "partuuid": "c", "fs": "ext4", "fs_uuid": "u", "label": "omarchy-a"}
            ],
            "free": []
        }))
        .unwrap();
        let plain = flow_layout(&gpt);
        let (mut worker, heard, _dir) = worker(false);
        let device = crate::demo::device();
        worker.device = Some(device.clone());
        let named = Whole { ipados_gb: Some(plain.ipados_gb), outside: plain.outside.iter().map(|p| (p.name.clone(), p.gb)).collect() };
        let whole = |named: Whole, id: &orchard_flow::DeviceId| Some(Approval { device: id.clone(), whole: Some(named), place: None });
        let goes = |worker: &Worker| {
            let (table, erase, as_whole) = worker.derive(&gpt).map_err(|_| "derive").unwrap();
            (flow_layout(&table).ipados_gb, erase.len(), as_whole)
        };
        // Nothing approved: as it is.
        assert_eq!(goes(&worker), (plain.ipados_gb, 0, false));
        // Approved as named: all room, and the erase is planned.
        worker.approval = whole(named.clone(), &device.id);
        let (ipados, erased, as_whole) = goes(&worker);
        assert!(ipados == 0 && erased > 0 && as_whole);
        // Withdrawn: the very next look erases nothing. (This was a list
        // the worker kept from its reading, and wrote into a later plan.)
        worker.approval = None;
        assert_eq!(goes(&worker), (plain.ipados_gb, 0, false));
        // Named otherwise, or for another device: nothing.
        worker.approval = whole(Whole { outside: vec![], ..named.clone() }, &device.id);
        assert_eq!(goes(&worker), (plain.ipados_gb, 0, false));
        worker.approval = whole(named.clone(), &orchard_flow::DeviceId("ffff".into()));
        assert_eq!(goes(&worker), (plain.ipados_gb, 0, false));
        // A reading says how it was made, and whose it is.
        worker.approval = whole(named, &device.id);
        worker.send_read(plain.clone(), false);
        worker.send_read(plain.clone(), true);
        assert!(matches!(heard.try_recv(), Ok(Event::EnvRead { device: id, .. }) if id == device.id));
        assert!(matches!(heard.try_recv(), Ok(Event::EnvReadWhole { device: id, .. }) if id == device.id));
        // The plan is refused unless the approved layout is the last reading.
        assert!(worker.approved().is_err());
        worker.approval = Some(Approval { device: device.id.clone(), whole: None, place: Some(plain) });
        assert!(worker.approved().is_ok());
    }

    #[test]
    fn flow_layout_counts_linux_and_boot_as_omarchys_and_the_rest_as_ipados() {
        let gpt = Gpt::from_inspect(&json!({
            "disk": {"path": "/dev/nvme0n1", "sector": 4096, "bytes": 128_000_000_000u64, "table_sha256": "t"},
            "partitions": [
                {"number": 1, "start": 6, "blocks": 15_625_000, "type": "7c3457ef-0000-11aa-aa11-00306543ecac", "partuuid": "a", "fs": "apfs", "fs_uuid": null, "label": null},
                {"number": 2, "start": 15_625_006, "blocks": 244_140, "name": "BOOT", "type": XBOOTLDR, "partuuid": "b", "fs": "vfat", "fs_uuid": "1A2B-3C4D", "label": "NO NAME"},
                {"number": 3, "start": 15_869_146, "blocks": 15_380_854, "name": "omarchy-a", "type": install_plan::ROOT_ARM64, "partuuid": "c", "fs": "ext4", "fs_uuid": "u", "label": "omarchy-a"}
            ],
            "free": []
        }))
        .unwrap();
        let layout = flow_layout(&gpt);
        assert_eq!((layout.total_gb, layout.ipados_gb), (128, 64));
        let names: Vec<&str> = layout.outside.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["BOOT", "omarchy-a"]);
        assert_eq!(layout.outside[1].filesystem, "ext4");
    }

    /// A phone whose table stays (the Galaxy S5): the system's partitions
    /// are what it erases and gets; Samsung's stay as iPadOS's would.
    #[test]
    fn a_table_that_stays_shows_the_partitions_the_system_takes() {
        const BASIC: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
        let gpt = Gpt::from_inspect(&json!({
            "disk": {"path": "/dev/mmcblk0", "sector": 512, "bytes": 15_758_000_128u64, "table_sha256": "t"},
            "partitions": [
                {"number": 1, "start": 8192, "blocks": 131_072, "name": "apnhlos", "type": BASIC, "partuuid": "a", "fs": null, "fs_uuid": null, "label": null},
                {"number": 24, "start": 7_000_000, "blocks": 409_600, "name": "cache", "type": BASIC, "partuuid": "c", "fs": "ext4", "fs_uuid": "u1", "label": null},
                {"number": 26, "start": 7_500_000, "blocks": 24_727_520, "name": "userdata", "type": BASIC, "partuuid": "d", "fs": "ext4", "fs_uuid": "u2", "label": null}
            ],
            "free": []
        }))
        .unwrap();
        let data = orchard_boards::catalog::InstallData {
            schema: 1,
            root: "userdata".into(),
            boot: Some("cache".into()),
            boot_fs: Some("ext2".into()),
            loader: Some("extlinux".into()),
            boot_image: None,
            source: "test".into(),
        };
        let (root, boot) = install_plan::in_place_parts(&gpt, &data).unwrap();
        let layout = in_place_layout(&gpt, &root, boot.as_ref());
        let names: Vec<&str> = layout.outside.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["userdata", "cache"]);
        assert_eq!((layout.total_gb, layout.ipados_gb), (16, 0));
        assert_eq!(layout.outside_bytes, (24_727_520 + 409_600) * 512);
        assert!(layout.has_room(&orchard_flow::Space::of(Some(8_000_000_000), None)));
    }

    /// A disk whose APFS container was deleted by hand: nothing is iPadOS's,
    /// the whole disk is room for the system, and nothing is there to erase.
    #[test]
    fn flow_layout_of_a_disk_without_ipados_is_all_room() {
        let gpt = Gpt::from_inspect(&json!({
            "disk": {"path": "/dev/nvme0n1", "sector": 4096, "bytes": 128_000_000_000u64, "table_sha256": "t"},
            "partitions": [],
            "free": [{"start": 6, "blocks": 31_249_989}]
        }))
        .unwrap();
        let layout = flow_layout(&gpt);
        assert_eq!((layout.total_gb, layout.ipados_gb, layout.outside.len()), (128, 0, 0));
        assert_eq!(layout.outside_bytes, 128_000_000_000);
        assert!(layout.has_room(&orchard_flow::Space::default()));
        assert!(install_plan::choose(&gpt, install_plan::DEFAULT_MINIMUM_BYTES).is_ok());
    }

    /// The split and the install plan count the space a system needs alike.
    #[test]
    fn the_flow_and_the_plan_count_the_same_boot_partition_and_default() {
        assert_eq!(orchard_flow::BOOT_BYTES, install_plan::BOOT_BYTES);
        assert_eq!(orchard_flow::Space::default().needed_bytes(), install_plan::DEFAULT_MINIMUM_BYTES + install_plan::BOOT_BYTES);
        assert_eq!(orchard_flow::Space::of(Some(6_000_000_000), None).minimum_bytes, install_plan::root_floor(Some(6_000_000_000)));
    }

    /// What the storage screen says goes and stays is what the plan does:
    /// the largest place is taken, and nothing beside it is erased.
    #[test]
    fn the_layout_says_what_the_plan_replaces() {
        const GB: u64 = 1_000_000_000 / 4096;
        let disk = |parts: &[(u64, &str, u64, u64)], free: &[(u64, u64)]| {
            let parts: Vec<_> = parts.iter().map(|(number, kind, start, gb)| json!({"number": number, "type": kind, "name": format!("p{number}"), "start": start * GB, "blocks": gb * GB, "partuuid": format!("g{number}")})).collect();
            let free: Vec<_> = free.iter().map(|(start, gb)| json!({"start": start * GB, "blocks": gb * GB})).collect();
            Gpt::from_inspect(&json!({"disk": {"path": "/dev/nvme0n1", "sector": 4096, "bytes": 128_000_000_000u64, "table_sha256": "t"}, "partitions": parts, "free": free})).unwrap()
        };
        const APFS: &str = "7c3457ef-0000-11aa-aa11-00306543ecac";
        let goes = |gpt: &Gpt| {
            let layout = flow_layout(gpt);
            let goes = layout.goes.clone().expect("a plan");
            let name = |i: Option<usize>| i.map(|i| layout.outside[i].name.clone());
            // As the plan itself, which removes what it replaces and no other.
            let replaced = match install_plan::choose(gpt, 0).unwrap().kind {
                install_plan::Kind::Replace(part) => Some(format!("p{}", part.number)),
                install_plan::Kind::Free => None,
            };
            assert_eq!(name(goes.replaces), replaced);
            (name(goes.replaces), name(goes.boot))
        };
        let root = install_plan::ROOT_ARM64;
        // Room beside iPadOS: nothing is replaced.
        assert_eq!(goes(&disk(&[(1, APFS, 1, 90)], &[(91, 30)])), (None, None));
        // One system with its boot partition: replaced, the boot stays.
        assert_eq!(goes(&disk(&[(1, APFS, 1, 90), (2, XBOOTLDR, 91, 1), (3, root, 92, 30)], &[])), (Some("p3".into()), Some("p2".into())));
        // Two systems: the larger is replaced, the other stays.
        assert_eq!(goes(&disk(&[(1, APFS, 1, 80), (2, XBOOTLDR, 81, 1), (3, root, 82, 10), (4, root, 92, 30)], &[])), (Some("p4".into()), Some("p2".into())));
        // More room beside a small system: that one stays.
        assert_eq!(goes(&disk(&[(1, APFS, 1, 80), (2, XBOOTLDR, 81, 1), (3, root, 82, 10)], &[(92, 30)])), (None, Some("p2".into())));
    }

    fn read_disk(path: &str, bytes: u64) -> Gpt {
        Gpt::from_inspect(&json!({
            "disk": {"path": path, "sector": 4096, "bytes": bytes, "table_sha256": "t"},
            "partitions": [],
            "free": [{"start": 6, "blocks": (bytes / 4096).saturating_sub(12)}]
        }))
        .unwrap()
    }

    /// `--disk` installs into the file only: the attached file is read, the
    /// device's own storage (an install system that didn't attach the file,
    /// tools#103) is refused before anything is planned.
    #[test]
    fn an_install_into_a_disk_file_reads_only_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("omarchy-a-n71m.img");
        let size = 64 << 20;
        crate::disk_file::create(&file, size).unwrap();
        assert!(check_disk_file(&read_disk("/dev/nbd0", size), Some(&file)).is_ok());

        let err = check_disk_file(&read_disk("/dev/nvme0n1", 32_000_000_000), Some(&file)).unwrap_err();
        assert_eq!(err.code, Code::Unsupported);
        let text = err.to_string();
        assert!(text.contains("/dev/nvme0n1") && text.contains(&file.display().to_string()), "{text}");
        // An install system that doesn't say how large its disk is can't show it read the file.
        assert!(check_disk_file(&read_disk("/dev/nbd0", 0), Some(&file)).is_err());
        // The device's own storage, of the file's very size.
        for own in ["/dev/nvme0n1", "/dev/mmcblk0", "/dev/nbd", "/dev/nbd0p1"] {
            assert!(check_disk_file(&read_disk(own, size), Some(&file)).is_err(), "{own}");
        }
    }

    #[test]
    fn without_a_disk_file_any_disk_is_the_devices_own() {
        assert!(check_disk_file(&read_disk("/dev/nvme0n1", 32_000_000_000), None).is_ok());
    }

    #[test]
    fn uuids_are_version_4() {
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
    }
}

/// The install system names its board from the device tree's first
/// compatible string; the 32-bit boards' trees keep Apple's target name
/// (`apple,n42ap`), the catalog the board's (`n42`). Other makers' trees
/// keep their own (`amzn,amazon-tank`), which the board's data lists.
fn same_board(reported: &str, board: &str, compatible: &[String]) -> bool {
    reported == board || reported.strip_suffix("ap") == Some(board) || compatible.iter().any(|c| c == reported)
}

/// New install systems name the device in the protocol. Older systems omit
/// that field, so the ECID already bound to this USB session supplies it.
/// Every ECID a session does report must identify the expected device.
fn same_ecid(protocol: Option<&str>, usb: Option<&str>, expected: &str) -> bool {
    let expected = crate::ecid_key(expected);
    let protocol = protocol.map(crate::ecid_key);
    let usb = usb.map(crate::ecid_key);
    let matches = |ecid: &String| ecid == &expected;
    match (protocol.as_ref(), usb.as_ref()) {
        (None, None) => false,
        (protocol, usb) => protocol.is_none_or(matches) && usb.is_none_or(matches),
    }
}

fn same_install_system(info: &proto::Info, usb: &orchard_usb::Device, ecid: &str, board: &str, compatible: &[String]) -> bool {
    same_ecid(info.ecid.as_deref(), usb.identity.ecid.as_deref(), ecid) && same_board(&info.board, board, compatible)
}

#[cfg(test)]
mod install_system_tests {
    use super::*;

    fn info(ecid: Option<&str>, board: &str) -> proto::Info {
        proto::Info {
            protocol: 1,
            ecid: ecid.map(str::to_owned),
            board: board.into(),
            boot_id: "boot".into(),
            phase: Phase::Ready,
            staged: Vec::new(),
            stream: None,
            record: None,
            error: None,
            features: Vec::new(),
        }
    }

    fn usb(location: &str, ecid: Option<&str>) -> orchard_usb::Device {
        orchard_usb::Device {
            mode: orchard_usb::Mode::Linux,
            system: Some(orchard_usb::System::Install),
            location: location.into(),
            address: 1,
            product: None,
            identity: orchard_usb::Identity { ecid: ecid.map(str::to_owned), ..Default::default() },
            approval_pending: false,
        }
    }

    #[test]
    fn apple_target_names_are_the_board() {
        assert!(super::same_board("n42ap", "n42", &[]));
        assert!(super::same_board("j71b", "j71b", &[]));
        assert!(!super::same_board("n41ap", "n42", &[]));
        assert!(super::same_board("amzn,amazon-tank", "tank", &["amzn,amazon-tank".to_owned()]));
        assert!(!super::same_board("amzn,amazon-tank", "tank", &[]));
    }

    /// The worker's own guard: it writes on nothing but the reading the
    /// flow approved for this device, and takes the whole disk only where
    /// the table it reads is what was named.
    #[test]
    fn the_worker_refuses_what_was_not_approved_for_this_reading() {
        use orchard_flow::agreed::{Approval, Whole};
        use orchard_flow::{DeviceId, Goes};
        let part = |name: &str, gb| orchard_flow::Partition { name: name.into(), filesystem: "ext4".into(), gb };
        let layout = |ipados_gb, outside: Vec<orchard_flow::Partition>| orchard_flow::Layout { total_gb: 128, ipados_gb, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, goes: Some(Goes { bytes: 1, replaces: None, boot: None }), outside, outside_bytes: 0, stays: vec![] };
        let device = crate::demo::device();
        let other = orchard_flow::Device { id: DeviceId("ffff".into()), ..device.clone() };
        let read = layout(96, vec![part("BOOT", 1), part("Debian", 31)]);
        let place = |layout: &orchard_flow::Layout| Approval { device: device.id.clone(), whole: None, place: Some(layout.clone()) };
        // Exactly the reading, for exactly this device.
        assert!(may_write(Some(&place(&read)), Some(&device), Some(&read)));
        assert!(!may_write(None, Some(&device), Some(&read)), "nothing approved");
        assert!(!may_write(Some(&place(&read)), Some(&other), Some(&read)), "approved for another device");
        assert!(!may_write(Some(&place(&read)), Some(&device), Some(&layout(96, vec![part("BOOT", 1), part("Fedora", 31)]))), "another reading");
        assert!(!may_write(Some(&place(&read)), Some(&device), None), "no reading");
        assert!(!may_write(Some(&Approval { place: None, ..place(&read) }), Some(&device), Some(&read)), "nothing to write on");
        // The whole disk: named, for this device, and the table as named.
        let named = Whole { ipados_gb: Some(96), outside: vec![("BOOT".into(), 1), ("Debian".into(), 31)] };
        let whole = Approval { device: device.id.clone(), whole: Some(named), place: None };
        assert!(may_take_whole(Some(&whole), Some(&device), &read));
        assert!(!may_take_whole(Some(&whole), Some(&other), &read), "another device");
        assert!(!may_take_whole(Some(&whole), Some(&device), &layout(96, vec![part("BOOT", 1), part("Debian", 20), part("Data", 11)])), "a partition nobody named");
        assert!(!may_take_whole(Some(&whole), Some(&device), &layout(64, vec![part("BOOT", 1), part("Debian", 31)])), "another size");
        assert!(!may_take_whole(Some(&place(&read)), Some(&device), &read), "a place is no whole disk");
        assert!(!may_take_whole(None, Some(&device), &read));
    }

    #[test]
    fn protocol_ecid_names_the_device() {
        assert!(same_install_system(&info(Some("aaaabbbbccc"), "p105ap"), &usb("port-1", None), "aaaabbbbccc", "p105", &[]));
    }

    #[test]
    fn usb_ecid_supplies_an_older_protocol() {
        assert!(same_install_system(
            &info(None, "p105ap"),
            &usb("port-1", Some("00000AAAABBBBCCC")),
            "aaaabbbbccc",
            "p105",
            &[]
        ));
    }

    #[test]
    fn conflicting_ecid_sources_fail_closed() {
        assert!(!same_install_system(
            &info(Some("aaaabbbbccc"), "p105ap"),
            &usb("port-1", Some("1234")),
            "aaaabbbbccc",
            "p105",
            &[]
        ));
        assert!(!same_install_system(
            &info(Some("1234"), "p105ap"),
            &usb("port-1", Some("aaaabbbbccc")),
            "aaaabbbbccc",
            "p105",
            &[]
        ));
    }

    #[test]
    fn an_install_system_without_either_ecid_fails_closed() {
        assert!(!same_install_system(&info(None, "p105ap"), &usb("port-1", None), "aaaabbbbccc", "p105", &[]));
    }

    #[test]
    fn a_reconnect_at_another_location_keeps_the_bound_identity() {
        let old = usb("port-1", Some("aaaabbbbccc"));
        let reconnected = usb("port-2", Some("00000aaaabbbbccc"));
        let reply = info(None, "p105ap");
        assert!(same_install_system(&reply, &old, "aaaabbbbccc", "p105", &[]));
        assert!(same_install_system(&reply, &reconnected, "aaaabbbbccc", "p105", &[]));
    }

    #[test]
    fn a_device_followed_to_another_port_is_still_checked_before_any_write() {
        // The boot chain follows a device to another port by its being the
        // only one there (Pongo may report no ECID); nothing is claimed on
        // that: the install system it starts must still name this device.
        let followed = |ecid| usb("0x120000", ecid);
        assert!(same_install_system(&info(Some("aaaabbbbccc"), "j71"), &followed(Some("aaaabbbbccc")), "aaaabbbbccc", "j71", &[]));
        assert!(!same_install_system(&info(Some("1234"), "j71"), &followed(None), "aaaabbbbccc", "j71", &[]));
        assert!(!same_install_system(&info(None, "j71"), &followed(Some("1234")), "aaaabbbbccc", "j71", &[]));
        assert!(!same_install_system(&info(None, "j71"), &followed(None), "aaaabbbbccc", "j71", &[]));
    }

    #[test]
    fn matching_identity_works_for_another_board() {
        assert!(same_install_system(
            &info(Some("11223344556677"), "j71b"),
            &usb("port-3", Some("0011223344556677")),
            "11223344556677",
            "j71b",
            &[]
        ));
        assert!(!same_install_system(
            &info(Some("11223344556677"), "j274ap"),
            &usb("port-3", Some("11223344556677")),
            "11223344556677",
            "j71b",
            &[]
        ));
    }
}
