//! Durable evidence for the autonomous launch which follows a guarded install.
//!
//! The receipt sits in the resize run directory. It binds the installed USB
//! identity and device-side boot evidence to the completed install journal.
//! Its fixed file is immutable: a second persist accepts the same evidence and
//! refuses every differing value.

use super::journal::{
    self, InstallLayoutBinding, Journal, LinuxRouteBinding, Operation, PhaseState, RunOutcome,
    TargetBinding, TerminalBinding, TerminalOutcome,
};
use base64::Engine;
use orchard_cache::{Code, Context, Error, Result};
use orchard_flow::LaunchReceipt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const KIND: &str = "orchard.autonomous-launch-qualification.v2";
const SCHEMA: u32 = 2;
const RECEIPT: &str = "autonomous-launch.json";
const LOCK: &str = "autonomous-launch.lock";
const MAX_BYTES: u64 = 256 << 10;
const BLS_ENTRY: &str = "orchard,m1n1-bls-entry";
const MAP_RUNS: &str = "orchard,m1n1-sftl-map-runs";
const LINUX_BYTES: &str = "orchard,m1n1-linux-bytes";
const INITRD_BYTES: &str = "orchard,m1n1-initrd-bytes";
const DEVICETREE_BYTES: &str = "orchard,m1n1-devicetree-bytes";
const BLS_ENTRY_PATH: &str = "orchard,m1n1-bls-entry-path";
const KERNEL_COMMAND_LINE: &str = "orchard,m1n1-kernel-command-line";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The installed USB device accepted before readiness was inspected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledUsbIdentity {
    pub mode: String,
    pub system: String,
    pub location: String,
    pub product: Option<String>,
    pub board: String,
    pub unit: String,
}

/// The qualified contents and ownership of `ready.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadinessEvidence {
    pub path: String,
    pub sha256: String,
    pub serial_boot_id: String,
    pub kernel_boot_id: String,
    pub ready_boot_id: String,
    pub size: u64,
    pub raw_base64: String,
    pub shell_pid: u32,
    pub shell_uid: u32,
    pub wayland_socket: String,
    pub wayland_socket_uid: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyRecord {
    boot_id: String,
    shell_pid: u32,
    wayland_socket: String,
}

/// One mounted partition from the installed system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MountedPartition {
    pub number: u32,
    pub device: String,
    pub filesystem: String,
    pub partuuid: String,
    pub filesystem_uuid: String,
}

/// The root and XBOOTLDR mounts seen by the installed system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MountedFilesystems {
    pub root: MountedPartition,
    pub boot: MountedPartition,
}

/// Device-side storage and BLS choices made by m1n1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutobootEvidence {
    pub chosen: BTreeMap<String, String>,
    pub bls_id: String,
    pub sftl_map_runs: u32,
    pub zimage_bytes: u64,
    pub dtb_bytes: u64,
    pub initrd_bytes: u64,
    pub bls_path: String,
    pub kernel_command_line: String,
}

/// Exact m1n1 input and the loader-only image transferred for this launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoaderEvidence {
    pub release: String,
    pub m1n1_revision: String,
    pub m1n1_source_key: String,
    pub m1n1_artifact_sha256: String,
    pub autoboot_macho_sha256: String,
    pub final_img3_sha256: String,
}

/// Owner-private evidence for one qualified autonomous installed launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualificationReceipt {
    pub kind: String,
    pub schema: u32,
    pub run_id: String,
    pub target: TargetBinding,
    pub journal_sha256: String,
    pub install_terminal: TerminalBinding,
    pub linux_route: LinuxRouteBinding,
    pub installed_usb: InstalledUsbIdentity,
    pub readiness: ReadinessEvidence,
    pub mounts: MountedFilesystems,
    pub autoboot: AutobootEvidence,
    pub loader: LoaderEvidence,
    pub proxy_opened: bool,
    pub receipt_sha256: String,
}

/// Persists a qualified launch beside its completed install journal.
///
/// Repeating this call is idempotent only when every bound value is equal.
/// Existing evidence is never replaced.
pub fn persist(
    directory: &Path,
    journal: &Journal,
    launch: &LaunchReceipt,
) -> Result<QualificationReceipt> {
    validate_directory(directory)?;
    let _lock = open_lock(directory)?;
    let expected = build(journal, launch)?;
    let path = directory.join(RECEIPT);

    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let stored = decode(&read_bounded(&path)?)?;
            if stored != expected {
                return Err(device_changed(
                    "the autonomous launch receipt contains different evidence",
                ));
            }
            // A prior caller can fail after publishing the complete inode but
            // before syncing the directory. An equal retry closes that
            // durability window and then proves the named file stayed equal.
            sync_dir(directory)?;
            let durable = decode(&read_bounded(&path)?)?;
            if durable != expected {
                return Err(device_changed(
                    "the autonomous launch receipt changed during durability repair",
                ));
            }
            Ok(durable)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if expected.install_terminal.installed_entry.is_none() {
                return Err(refused("the legacy install terminal did not retain the selected BLS file"));
            }
            persist_new(directory, &path, &expected)?;
            Ok(expected)
        }
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

/// Reopens a stored launch receipt against the exact completed journal.
///
/// The journal comparison rejects a receipt copied from another run, target,
/// route, or completed install even when the copied receipt has a valid digest.
pub fn open(directory: &Path, expected_journal: &Journal) -> Result<QualificationReceipt> {
    validate_directory(directory)?;
    let _lock = open_lock(directory)?;
    let path = directory.join(RECEIPT);
    let receipt = decode(&read_bounded(&path)?)?;
    match_journal(&receipt, expected_journal)?;
    Ok(receipt)
}

/// Reopens the stored launch receipt when qualification already completed.
///
/// Absence is the only state which permits another autonomous launch. A
/// present file is authenticated against the completed journal before it is
/// returned.
pub fn open_optional(
    directory: &Path,
    expected_journal: &Journal,
) -> Result<Option<QualificationReceipt>> {
    validate_directory(directory)?;
    let _lock = open_lock(directory)?;
    let path = directory.join(RECEIPT);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let receipt = decode(&read_bounded(&path)?)?;
            match_journal(&receipt, expected_journal)?;
            Ok(Some(receipt))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn build(journal: &Journal, launch: &LaunchReceipt) -> Result<QualificationReceipt> {
    let (install_terminal, layout) = completed_install(journal)?;
    validate_launch(journal, layout, launch)?;

    let mut receipt = QualificationReceipt {
        kind: KIND.into(),
        schema: SCHEMA,
        run_id: journal.binding.run_id.clone(),
        target: journal.binding.target.clone(),
        journal_sha256: journal_digest(journal)?,
        install_terminal: install_terminal.clone(),
        linux_route: journal.binding.routes.linux.clone(),
        installed_usb: InstalledUsbIdentity {
            mode: "linux".into(),
            system: "installed".into(),
            location: launch.installed_location.clone(),
            product: launch.installed_product.clone(),
            board: launch.board.clone(),
            unit: launch.unit.clone(),
        },
        readiness: ReadinessEvidence {
            path: launch.ready_path.clone(),
            sha256: launch.ready_sha256.clone(),
            serial_boot_id: launch.boot_id.clone(),
            kernel_boot_id: launch.kernel_boot_id.clone(),
            ready_boot_id: launch.ready_boot_id.clone(),
            size: launch.ready_size,
            raw_base64: launch.ready_raw_base64.clone(),
            shell_pid: launch.shell_pid,
            shell_uid: launch.shell_uid,
            wayland_socket: launch.wayland_socket.clone(),
            wayland_socket_uid: launch.wayland_socket_uid,
        },
        mounts: MountedFilesystems {
            root: mount(
                &layout.root,
                &launch.root_device,
                &launch.root_filesystem,
                &layout.root.partuuid,
                &launch.root_filesystem_uuid,
            ),
            boot: mount(
                &layout.boot,
                &launch.boot_device,
                &launch.boot_filesystem,
                &launch.boot_partuuid,
                &layout.boot.filesystem_uuid,
            ),
        },
        autoboot: AutobootEvidence {
            chosen: launch.chosen.clone(),
            bls_id: launch.bls_entry.clone(),
            sftl_map_runs: launch.sftl_map_runs,
            zimage_bytes: launch.linux_bytes,
            dtb_bytes: launch.devicetree_bytes,
            initrd_bytes: launch.initrd_bytes,
            bls_path: launch.bls_entry_path.clone(),
            kernel_command_line: launch.kernel_command_line.clone(),
        },
        loader: LoaderEvidence {
            release: launch.loader_release.clone(),
            m1n1_revision: launch.m1n1_revision.clone(),
            m1n1_source_key: launch.m1n1_source_key.clone(),
            m1n1_artifact_sha256: launch.m1n1_artifact_sha256.clone(),
            autoboot_macho_sha256: launch.autoboot_macho_sha256.clone(),
            final_img3_sha256: launch.final_img3_sha256.clone(),
        },
        proxy_opened: launch.proxy_opened,
        receipt_sha256: String::new(),
    };
    receipt.receipt_sha256 = receipt_digest(&receipt)?;
    validate_receipt(&receipt)?;
    match_journal(&receipt, journal)?;
    Ok(receipt)
}

fn mount(
    partition: &journal::InstallPartitionBinding,
    device: &str,
    filesystem: &str,
    partuuid: &str,
    filesystem_uuid: &str,
) -> MountedPartition {
    MountedPartition {
        number: partition.number,
        device: device.into(),
        filesystem: filesystem.into(),
        partuuid: partuuid.into(),
        filesystem_uuid: filesystem_uuid.into(),
    }
}

fn completed_install(journal: &Journal) -> Result<(&TerminalBinding, &InstallLayoutBinding)> {
    journal::validate_journal(journal)?;
    if journal.outcome != RunOutcome::Completed {
        return Err(refused("the install journal is not complete"));
    }
    let phase = journal
        .phases
        .iter()
        .find(|phase| phase.operation == Operation::OrchardInstall)
        .ok_or_else(|| format_error("the install journal lacks its install phase"))?;
    if phase.state != PhaseState::Completed {
        return Err(refused("the install phase is not complete"));
    }
    let terminal = phase
        .attempts
        .last()
        .and_then(|attempt| attempt.terminal.as_ref())
        .filter(|terminal| terminal.outcome == TerminalOutcome::Ok)
        .ok_or_else(|| format_error("the install phase lacks its successful terminal"))?;
    let layout = journal
        .install_layout
        .as_ref()
        .ok_or_else(|| format_error("the completed install lacks its bound layout"))?;
    Ok((terminal, layout))
}

fn validate_launch(
    journal: &Journal,
    layout: &InstallLayoutBinding,
    launch: &LaunchReceipt,
) -> Result<()> {
    let linux = &journal.binding.routes.linux;
    if launch.proxy_opened {
        return Err(refused(
            "the qualified autonomous launch opened the m1n1 proxy",
        ));
    }
    if launch.boot_id != launch.kernel_boot_id || launch.boot_id != launch.ready_boot_id {
        return Err(device_changed(
            "the serial marker, kernel and ready record name different boots",
        ));
    }
    if launch.board != journal.binding.target.board {
        return Err(device_changed(
            "the installed USB board differs from the resize target",
        ));
    }
    if launch.m1n1_revision != linux.m1n1_revision
        || launch.m1n1_source_key != linux.m1n1_source_key
        || launch.m1n1_artifact_sha256 != linux.m1n1.sha256
    {
        return Err(device_changed(
            "the autonomous loader differs from the pinned Linux route",
        ));
    }
    if launch.root_filesystem_uuid != layout.root.filesystem_uuid
        || launch.boot_partuuid != layout.boot.partuuid
    {
        return Err(device_changed(
            "the installed storage identities differ from the completed install layout",
        ));
    }
    require_mount(&layout.root, &launch.root_device, &launch.root_filesystem)?;
    require_mount(&layout.boot, &launch.boot_device, &launch.boot_filesystem)?;
    Ok(())
}

fn require_mount(
    partition: &journal::InstallPartitionBinding,
    device: &str,
    filesystem: &str,
) -> Result<()> {
    let expected_device = format!("/dev/applesftl0p{}", partition.number);
    if device != expected_device || filesystem != partition.filesystem {
        return Err(device_changed(
            "the installed mount differs from the completed install layout",
        ));
    }
    Ok(())
}

fn match_journal(receipt: &QualificationReceipt, journal: &Journal) -> Result<()> {
    let (terminal, layout) = completed_install(journal)?;
    let linux = &journal.binding.routes.linux;
    let root = &receipt.mounts.root;
    let boot = &receipt.mounts.boot;
    if receipt.run_id != journal.binding.run_id
        || receipt.target != journal.binding.target
        || receipt.journal_sha256 != journal_digest(journal)?
        || &receipt.install_terminal != terminal
        || receipt.linux_route != *linux
        || !matches_installed_entry(&receipt.autoboot, terminal, layout)
        || !mount_matches(root, &layout.root)
        || !mount_matches(boot, &layout.boot)
        || receipt.loader.m1n1_revision != linux.m1n1_revision
        || receipt.loader.m1n1_source_key != linux.m1n1_source_key
        || receipt.loader.m1n1_artifact_sha256 != linux.m1n1.sha256
    {
        return Err(device_changed(
            "the autonomous launch receipt belongs to another install journal",
        ));
    }
    Ok(())
}

fn matches_installed_entry(boot: &AutobootEvidence, terminal: &TerminalBinding, layout: &InstallLayoutBinding) -> bool {
    let Some(stem) = terminal.installed_entry.as_deref() else {
        // Previously recorded v2 receipts compared the BLS ID with the
        // distro ID. A missing entry cannot authorize a fresh publication.
        return boot.bls_id == layout.entry_id;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let id = stem.rsplit_once('+').and_then(|(id, counter)| {
        let (left, done) = counter.split_once('-').unwrap_or((counter, "0"));
        (digits(left) && digits(done)).then_some(id)
    }).unwrap_or(stem);
    layout.owns_entry(stem) && boot.bls_id == id && boot.bls_path == format!("/loader/entries/{stem}.conf")
}

fn mount_matches(mount: &MountedPartition, partition: &journal::InstallPartitionBinding) -> bool {
    mount.number == partition.number
        && mount.device == format!("/dev/applesftl0p{}", partition.number)
        && mount.filesystem == partition.filesystem
        && mount.partuuid == partition.partuuid
        && mount.filesystem_uuid == partition.filesystem_uuid
}

fn validate_receipt(receipt: &QualificationReceipt) -> Result<()> {
    if receipt.kind != KIND || receipt.schema != SCHEMA {
        return Err(format_error(
            "the autonomous launch receipt has another kind or schema",
        ));
    }
    require_uuid(&receipt.run_id, "run UUID")?;
    require_sha(&receipt.journal_sha256, "install journal")?;
    require_sha(&receipt.receipt_sha256, "receipt")?;
    require_sha(&receipt.install_terminal.receipt_sha256, "install terminal")?;
    if receipt.install_terminal.outcome != TerminalOutcome::Ok {
        return Err(format_error(
            "the autonomous launch receipt has a failed install terminal",
        ));
    }
    if receipt.proxy_opened {
        return Err(format_error(
            "the autonomous launch receipt records a proxy fallback",
        ));
    }
    if receipt.installed_usb.mode != "linux"
        || receipt.installed_usb.system != "installed"
        || receipt.installed_usb.board != receipt.target.board
    {
        return Err(format_error(
            "the autonomous launch receipt has another installed USB identity",
        ));
    }
    require_text(&receipt.installed_usb.location, 1, 256, "USB location")?;
    if let Some(product) = &receipt.installed_usb.product {
        require_text(product, 1, 256, "USB product")?;
    }
    require_lower_hex(&receipt.installed_usb.unit, 12, "installed USB unit")?;
    require_absolute(&receipt.readiness.path, "ready path")?;
    require_sha(&receipt.readiness.sha256, "ready.json")?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&receipt.readiness.raw_base64)
        .map_err(|_| format_error("the autonomous launch ready record is not base64"))?;
    if raw.is_empty()
        || raw.len() > 4096
        || receipt.readiness.size != raw.len() as u64
        || base64::engine::general_purpose::STANDARD.encode(&raw)
            != receipt.readiness.raw_base64
        || format!("{:x}", Sha256::digest(&raw)) != receipt.readiness.sha256
    {
        return Err(format_error(
            "the autonomous launch ready record bytes are invalid",
        ));
    }
    let ready: ReadyRecord = serde_json::from_slice(&raw)
        .map_err(|_| format_error("the autonomous launch ready record fields are invalid"))?;
    require_uuid(&receipt.readiness.serial_boot_id, "serial boot ID")?;
    require_uuid(&receipt.readiness.kernel_boot_id, "kernel boot ID")?;
    require_uuid(&receipt.readiness.ready_boot_id, "ready record boot ID")?;
    if receipt.readiness.serial_boot_id != receipt.readiness.kernel_boot_id
        || receipt.readiness.serial_boot_id != receipt.readiness.ready_boot_id
        || receipt.readiness.serial_boot_id != ready.boot_id
        || receipt.readiness.shell_pid != ready.shell_pid
        || receipt.readiness.wayland_socket != ready.wayland_socket
    {
        return Err(format_error(
            "the autonomous launch receipt names different Linux boots",
        ));
    }
    if receipt.readiness.shell_pid <= 1
        || receipt.readiness.shell_uid == 0
        || receipt.readiness.wayland_socket_uid == 0
    {
        return Err(format_error(
            "the autonomous launch receipt has invalid desktop ownership",
        ));
    }
    require_wayland_socket(
        &receipt.readiness.wayland_socket,
        receipt.readiness.shell_uid,
    )?;
    if receipt.readiness.shell_uid != receipt.readiness.wayland_socket_uid {
        return Err(format_error(
            "the autonomous launch receipt has different desktop owners",
        ));
    }
    require_printable_text(&receipt.autoboot.bls_id, 1, 512, "BLS entry")?;
    require_bls_path(&receipt.autoboot.bls_path)?;
    require_kernel_command_line(&receipt.autoboot.kernel_command_line)?;
    if receipt.autoboot.sftl_map_runs == 0
        || receipt.autoboot.zimage_bytes == 0
        || receipt.autoboot.dtb_bytes == 0
        || receipt.autoboot.initrd_bytes == 0
    {
        return Err(format_error(
            "the autonomous launch receipt lacks device-side boot evidence",
        ));
    }
    let expected_chosen = BTreeMap::from([
        (BLS_ENTRY.into(), receipt.autoboot.bls_id.clone()),
        (MAP_RUNS.into(), receipt.autoboot.sftl_map_runs.to_string()),
        (
            LINUX_BYTES.into(),
            receipt.autoboot.zimage_bytes.to_string(),
        ),
        (
            INITRD_BYTES.into(),
            receipt.autoboot.initrd_bytes.to_string(),
        ),
        (
            DEVICETREE_BYTES.into(),
            receipt.autoboot.dtb_bytes.to_string(),
        ),
        (BLS_ENTRY_PATH.into(), receipt.autoboot.bls_path.clone()),
        (
            KERNEL_COMMAND_LINE.into(),
            receipt.autoboot.kernel_command_line.clone(),
        ),
    ]);
    if receipt.autoboot.chosen != expected_chosen {
        return Err(format_error(
            "the autonomous launch receipt has conflicting chosen properties",
        ));
    }
    require_text(&receipt.loader.release, 1, 256, "loader release")?;
    require_lower_hex(&receipt.loader.m1n1_revision, 40, "m1n1 revision")?;
    require_sha(&receipt.loader.m1n1_source_key, "m1n1 source key")?;
    require_sha(&receipt.loader.m1n1_artifact_sha256, "m1n1 artifact")?;
    require_sha(&receipt.loader.autoboot_macho_sha256, "autoboot Mach-O")?;
    require_sha(&receipt.loader.final_img3_sha256, "autoboot IMG3")?;
    require_partition(&receipt.mounts.root, 3, "ext4")?;
    require_partition(&receipt.mounts.boot, 4, "vfat")?;
    if receipt.loader.m1n1_revision != receipt.linux_route.m1n1_revision
        || receipt.loader.m1n1_source_key != receipt.linux_route.m1n1_source_key
        || receipt.loader.m1n1_artifact_sha256 != receipt.linux_route.m1n1.sha256
    {
        return Err(format_error(
            "the autonomous launch receipt has conflicting m1n1 evidence",
        ));
    }
    Ok(())
}

fn require_partition(mount: &MountedPartition, number: u32, filesystem: &str) -> Result<()> {
    if mount.number != number
        || mount.device != format!("/dev/applesftl0p{number}")
        || mount.filesystem != filesystem
    {
        return Err(format_error(
            "the autonomous launch receipt has another installed mount",
        ));
    }
    require_uuid(&mount.partuuid, "partition UUID")?;
    require_text(&mount.filesystem_uuid, 1, 64, "filesystem UUID")
}

fn persist_new(directory: &Path, target: &Path, receipt: &QualificationReceipt) -> Result<()> {
    persist_new_with(directory, target, receipt, |_| Ok(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistStage {
    TempFsync,
    Published,
    DirectoryFsync,
    Readback,
}

fn persist_new_with(
    directory: &Path,
    target: &Path,
    receipt: &QualificationReceipt,
    mut checkpoint: impl FnMut(PersistStage) -> Result<()>,
) -> Result<()> {
    let bytes = encode(receipt)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the autonomous launch receipt exceeds its size limit",
        ));
    }
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = directory.join(format!(
        ".autonomous-launch.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let result = (|| {
        let mut file = create_private(&temporary)?;
        file.write_all(&bytes).context(temporary.display())?;
        file.sync_all().context(temporary.display())?;
        validate_private_file(&temporary, &file, bytes.len() as u64)?;
        checkpoint(PersistStage::TempFsync)?;

        // A hard-link publish is create-if-absent. It cannot replace a file
        // which appeared after the initial absence check.
        fs::hard_link(&temporary, target).context(target.display())?;
        checkpoint(PersistStage::Published)?;
        fs::remove_file(&temporary).context(temporary.display())?;
        sync_dir(directory)?;
        checkpoint(PersistStage::DirectoryFsync)?;

        let written = read_bounded(target)?;
        checkpoint(PersistStage::Readback)?;
        if decode(&written)? != *receipt {
            return Err(format_error(
                "the durable autonomous launch receipt changed",
            ));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn encode(receipt: &QualificationReceipt) -> Result<Vec<u8>> {
    validate_receipt(receipt)?;
    if receipt.receipt_sha256 != receipt_digest(receipt)? {
        return Err(format_error(
            "the autonomous launch receipt digest is corrupt",
        ));
    }
    canonical_bytes(&serde_json::to_value(receipt).map_err(|error| {
        format_error(format!("cannot encode autonomous launch receipt: {error}"))
    })?)
}

fn decode(bytes: &[u8]) -> Result<QualificationReceipt> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!(
            "the autonomous launch receipt is invalid JSON: {error}"
        ))
    })?;
    if canonical_bytes(&value)?.as_slice() != bytes {
        return Err(format_error(
            "the autonomous launch receipt is not canonical JSON",
        ));
    }
    let receipt: QualificationReceipt = serde_json::from_value(value).map_err(|error| {
        format_error(format!(
            "the autonomous launch receipt fields are invalid: {error}"
        ))
    })?;
    validate_receipt(&receipt)?;
    if receipt.receipt_sha256 != receipt_digest(&receipt)? {
        return Err(format_error(
            "the autonomous launch receipt digest is corrupt",
        ));
    }
    Ok(receipt)
}

fn receipt_digest(receipt: &QualificationReceipt) -> Result<String> {
    let mut value = serde_json::to_value(receipt).map_err(|error| {
        format_error(format!("cannot digest autonomous launch receipt: {error}"))
    })?;
    value
        .as_object_mut()
        .expect("qualification receipt object")
        .remove("receipt_sha256");
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn journal_digest(journal: &Journal) -> Result<String> {
    let value = serde_json::to_value(journal)
        .map_err(|error| format_error(format!("cannot digest install journal: {error}")))?;
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn canonical_bytes(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical(value.clone()))
        .map_err(|error| format_error(format!("cannot encode canonical JSON: {error}")))
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

fn open_lock(directory: &Path) -> Result<File> {
    let path = directory.join(LOCK);
    let (file, created) = match create_private(&path) {
        Ok(file) => (file, true),
        Err(_error) if file_exists(&path) => (open_private(&path)?, false),
        Err(error) => return Err(error),
    };
    if created {
        file.sync_all().context(path.display())?;
        sync_dir(directory)?;
    }
    validate_private_file(&path, &file, 0)?;
    match file.try_lock() {
        Ok(()) => {
            validate_private_file(&path, &file, 0)?;
            Ok(file)
        }
        Err(fs::TryLockError::WouldBlock) => Err(Error::new(
            Code::Locked,
            "another process holds the autonomous launch receipt",
        )),
        Err(fs::TryLockError::Error(error)) => Err(Error::from(error).context(path.display())),
    }
}

fn file_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    private_options(&mut options, 0o600);
    let file = options.open(path).context(path.display())?;
    set_file_mode(&file, 0o600, path)?;
    Ok(file)
}

fn open_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    private_options(&mut options, 0);
    options.open(path).context(path.display())
}

#[cfg(unix)]
fn private_options(options: &mut OpenOptions, mode: u32) {
    use std::os::unix::fs::OpenOptionsExt;
    options
        .mode(mode)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
}

#[cfg(not(unix))]
fn private_options(_options: &mut OpenOptions, _mode: u32) {}

fn validate_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || !mode_is(&metadata, 0o700)
        || !owned_by_current_user(&metadata)
    {
        return Err(format_error(
            "the autonomous launch run directory is not private",
        ));
    }
    Ok(())
}

fn validate_private_file(path: &Path, file: &File, expected_len: u64) -> Result<()> {
    let named = fs::symlink_metadata(path).context(path.display())?;
    let opened = file.metadata().context(path.display())?;
    if !named.file_type().is_file()
        || named.file_type().is_symlink()
        || !mode_is(&named, 0o600)
        || !owned_by_current_user(&named)
        || named.len() != expected_len
        || !same_file(&named, &opened)
        || links(&named) != 1
    {
        return Err(format_error(
            "the autonomous launch receipt file is not private",
        ));
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    read_bounded_with(path, || {})
}

fn read_bounded_with(path: &Path, after_open: impl FnOnce()) -> Result<Vec<u8>> {
    let mut file = open_private(path)?;
    let length = file.metadata().context(path.display())?.len();
    if length == 0 || length > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the autonomous launch receipt has an invalid size",
        ));
    }
    validate_private_file(path, &file, length)?;
    after_open();
    let mut bytes = Vec::with_capacity(length as usize);
    (&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    if bytes.len() as u64 != length {
        return Err(format_error(
            "the autonomous launch receipt changed while it was read",
        ));
    }
    validate_private_file(path, &file, length)?;
    Ok(bytes)
}

#[cfg(unix)]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}

#[cfg(not(unix))]
fn same_file(_left: &fs::Metadata, _right: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn links(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.nlink()
}

#[cfg(not(unix))]
fn links(_metadata: &fs::Metadata) -> u64 {
    1
}

#[cfg(unix)]
fn owned_by_current_user(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_current_user(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn mode_is(metadata: &fs::Metadata, expected: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777 == expected
}

#[cfg(not(unix))]
fn mode_is(_metadata: &fs::Metadata, _expected: u32) -> bool {
    true
}

fn set_file_mode(file: &File, mode: u32, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .context(path.display())?;
    }
    #[cfg(not(unix))]
    let _ = (file, mode, path);
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|file| file.sync_all())
        .context(path.display())?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn require_text(value: &str, min: usize, max: usize, name: &str) -> Result<()> {
    if !(min..=max).contains(&value.len()) || value.chars().any(char::is_control) {
        return Err(format_error(format!(
            "the autonomous launch {name} is invalid"
        )));
    }
    Ok(())
}

fn bls_character(character: char) -> bool {
    character == ' '
        || character.is_ascii_graphic()
        || (!character.is_ascii() && character.is_alphanumeric())
}

fn require_printable_text(value: &str, min: usize, max: usize, name: &str) -> Result<()> {
    if !(min..=max).contains(&value.len()) || !value.chars().all(bls_character) {
        return Err(format_error(format!(
            "the autonomous launch {name} is invalid"
        )));
    }
    Ok(())
}

fn require_bls_path(value: &str) -> Result<()> {
    let relative = value.strip_prefix("/loader/entries/").unwrap_or("");
    if value.len() > 512
        || !value.chars().all(bls_character)
        || relative.len() <= ".conf".len()
        || relative.contains('/')
        || !relative.ends_with(".conf")
    {
        return Err(format_error(
            "the autonomous launch BLS entry path is invalid",
        ));
    }
    Ok(())
}

fn require_wayland_socket(value: &str, uid: u32) -> Result<()> {
    require_text(value, 1, 108, "Wayland socket")?;
    let prefix = format!("/run/user/{uid}/");
    if !value.starts_with(&prefix)
        || value.contains("//")
        || value.contains("/./")
        || value.contains("/../")
        || value.ends_with('/')
        || value.ends_with("/.")
        || value.ends_with("/..")
    {
        return Err(format_error(
            "the autonomous launch Wayland socket is invalid",
        ));
    }
    Ok(())
}

fn require_kernel_command_line(value: &str) -> Result<()> {
    if value.len() > 1023 || value.contains('\0') {
        return Err(format_error(
            "the autonomous launch kernel command line is invalid",
        ));
    }
    Ok(())
}

fn require_absolute(value: &str, name: &str) -> Result<()> {
    require_text(value, 1, 1024, name)?;
    if !Path::new(value).is_absolute() {
        return Err(format_error(format!(
            "the autonomous launch {name} is not absolute"
        )));
    }
    Ok(())
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    require_lower_hex(value, 64, name)
}

fn require_lower_hex(value: &str, length: usize, name: &str) -> Result<()> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!(
            "the autonomous launch {name} is invalid"
        )));
    }
    Ok(())
}

fn require_uuid(value: &str, name: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let valid = bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|index| bytes[*index] == b'-')
        && bytes.iter().enumerate().all(|(index, byte)| {
            [8, 13, 18, 23].contains(&index)
                || byte.is_ascii_digit()
                || (b'a'..=b'f').contains(byte)
        });
    if !valid {
        return Err(format_error(format!(
            "the autonomous launch {name} is invalid"
        )));
    }
    Ok(())
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message)
}

fn device_changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message)
}

#[cfg(test)]
#[path = "launch_receipt_tests.rs"]
mod tests;
