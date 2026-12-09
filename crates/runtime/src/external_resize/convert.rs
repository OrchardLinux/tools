//! Typed requests and authenticated result conversion for Resize HFS.
//!
//! The process protocol proves that a terminal belongs to one prepared
//! request. This module adds the operation-specific contract: it builds only
//! the qualified P105 requests and turns reviewed terminals into journal
//! evidence. Recovery tickets are reopened independently from their protected
//! records directory and checked as storage input rather than trusted as
//! terminal JSON.

use super::journal::{
    DriverMutationEvidence, IdentityBinding, InstallLayoutBinding, InstallPartitionBinding,
    InstallTableBinding, Operation, PlanBinding, TargetBinding, TerminalBinding, TerminalOutcome,
    TicketBinding,
};
use super::protocol::Terminal;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use orchard_boards::install_plan::{self, Layout};
use orchard_cache::{Code, Error, Result};
use orchard_formats::lwvm;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

const PROTOCOL: u32 = 1;
const DATA_TARGET_BYTES: u64 = 40 << 30;
const CAPACITY_BYTES: u64 = 64_000_000_000;
const BLOCK_BYTES: u64 = 4096;
const CHUNK_BYTES: u64 = 64 << 20;
const TICKET_LIMIT: u64 = 32 << 10;
const TICKET_NAME: &str = "ResizeHFS-Recovery.json";
const TICKET_KIND: &str = "resize-hfs.recovery.v1";
const COLLECT_KIND: &str = "resize-hfs.ios-collect-ticket.v1";
const SYSTEM_BEGIN: u64 = 24_576;
const SYSTEM_END: u64 = 2_716_184_576;
const DATA_END: u64 = 63_417_901_056;
const LINUX_BEGIN: u64 = SYSTEM_END + DATA_TARGET_BYTES;
const LINUX_BYTES: u64 = DATA_END - LINUX_BEGIN;
const LINUX_CELLS: u32 = 265;
const SYSTEM_DESCRIPTOR: usize = 0x200;
const DATA_DESCRIPTOR: usize = 0x280;
const LINUX_DESCRIPTOR: usize = 0x300;
const MAP: usize = 0x800;
const HFS_TYPE: [u8; 16] = [
    0x48, 0x46, 0x53, 0x00, 0x00, 0x00, 0x11, 0xaa, 0xaa, 0x11, 0x00, 0x30, 0x65, 0x43, 0xec, 0xac,
];
const LINUX_TYPE: [u8; 16] = [
    0x0f, 0xc6, 0x3d, 0xaf, 0x84, 0x83, 0x47, 0x72, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];

/// The immutable fields shared by every driver request in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub run_id: String,
    pub target: TargetBinding,
    pub records_directory: PathBuf,
}

/// One private OpenSSH configuration and the alias it defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ssh {
    pub alias: String,
    pub config: PathBuf,
}

/// Which mutation an authenticated status observation inspects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusTarget {
    IosShrink { ssh: Ssh },
    LinuxApply { ssh: Ssh, ticket: PathBuf },
}

/// The eight driver operations used by an install, plus mutation status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverRequest {
    IosPrepare {
        ssh: Ssh,
    },
    IosPlan {
        ssh: Ssh,
    },
    IosShrink {
        ssh: Ssh,
        plan_id: String,
        dispatch_intent_sha256: String,
    },
    IosCollectTicket {
        ssh: Ssh,
        plan_id: String,
    },
    NativeProve {
        ssh: Ssh,
        ticket: PathBuf,
    },
    LinuxPreflight {
        ssh: Ssh,
        ticket: PathBuf,
    },
    LinuxApply {
        ssh: Ssh,
        ticket: PathBuf,
        plan_id: String,
        dispatch_intent_sha256: String,
    },
    IosVerify {
        ssh: Ssh,
        ticket: PathBuf,
    },
    Status {
        target: StatusTarget,
        plan_id: String,
        dispatch_intent_sha256: String,
    },
}

/// Geometry independently recovered from the allocated LwVM header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxGeometry {
    pub number: usize,
    pub partuuid: String,
    pub virtual_begin: u64,
    pub virtual_end: u64,
    pub physical_begin: u64,
    pub bytes: u64,
    pub chunk_bytes: u64,
    pub mapped_chunks: u32,
}

/// The ticket material an install guard needs to qualify the later p3 split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedP105Ticket {
    pub path: PathBuf,
    pub ticket_sha256: String,
    pub material_sha256: String,
    pub recovery_plan_id: String,
    pub resize_plan_id: String,
    pub before_header: [u8; lwvm::HEADER_BYTES],
    pub allocated_header: [u8; lwvm::HEADER_BYTES],
    pub volume_identity: [u8; 12],
    pub linux: LinuxGeometry,
}

/// Both durable journal evidence and the full ticket needed by InstallGuard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedTicket {
    pub binding: TicketBinding,
    pub verified: VerifiedP105Ticket,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallDiskPlan {
    path: String,
    sector: u64,
    table: String,
    table_sha256: String,
    header: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallRootPlan {
    number: u32,
    start: u64,
    blocks: u64,
    partuuid: String,
    create: bool,
    split: bool,
    fs_uuid: String,
    fs: String,
    label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallBootPlan {
    number: u32,
    start: u64,
    blocks: u64,
    partuuid: String,
    create: bool,
    fs_uuid: String,
}

/// Builds the exact field set accepted by the final Resize HFS protocol.
pub fn request(context: &RequestContext, operation: &DriverRequest) -> Result<Value> {
    validate_context(context)?;
    let mut value = serde_json::Map::new();
    value.insert("protocol".into(), json!(PROTOCOL));
    value.insert(
        "operation".into(),
        Value::String(operation_name(operation).into()),
    );
    value.insert("run_id".into(), Value::String(context.run_id.clone()));
    value.insert("target".into(), request_target(&context.target));
    value.insert(
        "records_directory".into(),
        Value::String(path_text(&context.records_directory, "records directory")?),
    );

    match operation {
        DriverRequest::IosPrepare { ssh } => {
            add_environment_and_ssh(&mut value, "ios", ssh)?;
        }
        DriverRequest::IosPlan { ssh } => {
            add_environment_and_ssh(&mut value, "ios", ssh)?;
            add_ios_policy(&mut value);
        }
        DriverRequest::IosShrink {
            ssh,
            plan_id,
            dispatch_intent_sha256,
        } => {
            require_sha(plan_id, "iOS resize plan")?;
            require_sha(dispatch_intent_sha256, "iOS dispatch intent")?;
            add_environment_and_ssh(&mut value, "ios", ssh)?;
            add_ios_policy(&mut value);
            value.insert("plan_id".into(), Value::String(plan_id.clone()));
            value.insert(
                "dispatch_intent_sha256".into(),
                Value::String(dispatch_intent_sha256.clone()),
            );
        }
        DriverRequest::IosCollectTicket { ssh, plan_id } => {
            require_sha(plan_id, "iOS resize plan")?;
            add_environment_and_ssh(&mut value, "ios", ssh)?;
            add_ios_policy(&mut value);
            value.insert("plan_id".into(), Value::String(plan_id.clone()));
        }
        DriverRequest::NativeProve { ssh, ticket } => {
            add_environment_and_ssh(&mut value, "native", ssh)?;
            add_ticket(&mut value, ticket)?;
        }
        DriverRequest::LinuxPreflight { ssh, ticket } => {
            add_environment_and_ssh(&mut value, "linux", ssh)?;
            add_ticket(&mut value, ticket)?;
        }
        DriverRequest::LinuxApply {
            ssh,
            ticket,
            plan_id,
            dispatch_intent_sha256,
        } => {
            require_sha(plan_id, "Linux recovery plan")?;
            require_sha(dispatch_intent_sha256, "Linux dispatch intent")?;
            add_environment_and_ssh(&mut value, "linux", ssh)?;
            add_ticket(&mut value, ticket)?;
            value.insert("plan_id".into(), Value::String(plan_id.clone()));
            value.insert(
                "dispatch_intent_sha256".into(),
                Value::String(dispatch_intent_sha256.clone()),
            );
        }
        DriverRequest::IosVerify { ssh, ticket } => {
            add_environment_and_ssh(&mut value, "ios", ssh)?;
            add_ticket(&mut value, ticket)?;
        }
        DriverRequest::Status {
            target,
            plan_id,
            dispatch_intent_sha256,
        } => {
            require_sha(plan_id, "mutation status plan")?;
            require_sha(dispatch_intent_sha256, "mutation status intent")?;
            match target {
                StatusTarget::IosShrink { ssh } => {
                    add_environment_and_ssh(&mut value, "ios", ssh)?;
                }
                StatusTarget::LinuxApply { ssh, ticket } => {
                    add_environment_and_ssh(&mut value, "linux", ssh)?;
                    add_ticket(&mut value, ticket)?;
                }
            }
            value.insert("plan_id".into(), Value::String(plan_id.clone()));
            value.insert(
                "dispatch_intent_sha256".into(),
                Value::String(dispatch_intent_sha256.clone()),
            );
        }
    }
    Ok(Value::Object(value))
}

/// Converts a successful `ios-plan` terminal into the journal's reviewed plan.
pub fn plan_binding(terminal: &Terminal) -> Result<PlanBinding> {
    require_read_only_terminal(terminal, "ios-plan", "ok")?;
    let result: PlanResult = serde_json::from_value(
        terminal
            .result
            .clone()
            .ok_or_else(|| format_error("the iOS plan terminal has no result"))?,
    )
    .map_err(|error| format_error(format!("the iOS plan result is invalid: {error}")))?;
    require_sha(&result.plan_id, "iOS plan ID")?;
    require_sha(&result.plan.layout_id, "iOS layout ID")?;
    if terminal.plan_id.as_deref() != Some(result.plan_id.as_str())
        || result.plan.plan_id != result.plan_id
        || result.plan.schema_version != 1
        || result.plan.protocol != 2
        || result.plan.target_bytes != DATA_TARGET_BYTES
        || result.plan.filesystem_bytes <= DATA_TARGET_BYTES
        || result.plan.provider_bytes < result.plan.filesystem_bytes
        || result.plan.minimum_target_bytes > DATA_TARGET_BYTES
        || result.plan.filesystem_available_bytes > result.plan.filesystem_bytes
        || result.plan.filesystem_available_bytes % BLOCK_BYTES != 0
        || !result.plan.apply_available
        || !result.plan.reason.is_empty()
        || !policy_is_allocated(&result.ticket_policy)
        || !valid_mounted_geometry(&result.inspection, &result.plan)
    {
        return Err(format_error(
            "the iOS plan result differs from the qualified allocated-ticket plan",
        ));
    }
    require_sha(&terminal.receipt_sha256, "iOS plan terminal receipt")?;
    Ok(PlanBinding {
        plan_id: result.plan_id,
        receipt_sha256: terminal.receipt_sha256.clone(),
    })
}

/// Converts an authenticated driver terminal into the journal's terminal shape.
pub fn terminal_binding(
    operation: Operation,
    terminal: &Terminal,
    identity: IdentityBinding,
) -> Result<TerminalBinding> {
    if operation == Operation::OrchardInstall || terminal.operation != operation.as_str() {
        return Err(format_error("the driver terminal names another operation"));
    }
    require_sha(&terminal.receipt_sha256, "driver terminal receipt")?;
    require_sha(
        terminal
            .ssh_config_sha256
            .as_deref()
            .ok_or_else(|| format_error("the driver terminal has no SSH config receipt"))?,
        "driver SSH config",
    )?;
    let mutation = matches!(operation, Operation::IosShrink | Operation::LinuxApply);
    let evidence = match mutation {
        true => Some(mutation_evidence(terminal)?),
        false => {
            if terminal.mutation_count != 0
                || terminal.dispatch_state != "not-started"
                || terminal.intent_receipt_sha256.is_some()
                || terminal.dispatch_intent_sha256.is_some()
                || terminal.ledger_key.is_some()
            {
                return Err(format_error(
                    "the read-only driver terminal carries mutation evidence",
                ));
            }
            None
        }
    };
    let outcome = match terminal.status.as_str() {
        "ok" if terminal.needs_action.is_none() => TerminalOutcome::Ok,
        "needs-action"
            if operation == Operation::IosShrink
                && terminal.needs_action.as_deref() == Some("collect-ticket")
                && evidence.as_ref().is_some_and(completed_mutation) =>
        {
            TerminalOutcome::Ok
        }
        "needs-action" if !mutation && terminal.needs_action.is_some() => {
            TerminalOutcome::NeedsAction
        }
        "blocked-inspection" if terminal.needs_action.as_deref() == Some("inspect-media") => {
            TerminalOutcome::BlockedInspection
        }
        "failed" if terminal.needs_action.is_none() => TerminalOutcome::Failed,
        _ => {
            return Err(format_error(
                "the driver terminal status and evidence are inconsistent",
            ))
        }
    };
    if mutation
        && outcome == TerminalOutcome::Ok
        && !evidence.as_ref().is_some_and(completed_mutation)
    {
        return Err(format_error(
            "the completed mutation lacks durable driver evidence",
        ));
    }
    Ok(TerminalBinding {
        installed_entry: None,
        receipt_sha256: terminal.receipt_sha256.clone(),
        outcome,
        identity,
        mutation: evidence,
    })
}

/// Reopens and independently verifies the R1.4 allocated ticket named by an
/// `ios-collect-ticket` terminal.
pub fn collected_ticket(
    records_directory: &Path,
    terminal: &Terminal,
    reviewed_plan_id: &str,
    target: &TargetBinding,
) -> Result<CollectedTicket> {
    validate_target(target)?;
    require_sha(reviewed_plan_id, "reviewed iOS plan")?;
    require_read_only_terminal(terminal, "ios-collect-ticket", "ok")?;
    if terminal.plan_id.as_deref() != Some(reviewed_plan_id) || terminal.ticket_sha256.is_some() {
        return Err(format_error(
            "the collected-ticket terminal differs from the reviewed iOS plan",
        ));
    }
    let result: CollectResult = serde_json::from_value(
        terminal
            .result
            .clone()
            .ok_or_else(|| format_error("the collected-ticket terminal has no result"))?,
    )
    .map_err(|error| format_error(format!("the collected-ticket result is invalid: {error}")))?;
    validate_collect_result(&result, reviewed_plan_id, target)?;

    let expected_path = records_directory
        .join(&result.recovery_plan_id)
        .join(TICKET_NAME);
    let reported_path = PathBuf::from(&result.path);
    if !reported_path.is_absolute() || reported_path != expected_path {
        return Err(format_error(
            "the collected ticket path escaped its recovery-plan directory",
        ));
    }
    let (verified, document) = open_verified_ticket(
        records_directory,
        &result.recovery_plan_id,
        reviewed_plan_id,
        &result.ticket_sha256,
        &result.material_sha256,
        target,
    )?;

    let binding = TicketBinding {
        ticket_sha256: verified.ticket_sha256.clone(),
        layout_sha256: verified.material_sha256.clone(),
        resize_plan_id: reviewed_plan_id.into(),
        recovery_plan_id: verified.recovery_plan_id.clone(),
        before_header_sha256: hex_digest(&verified.before_header),
        allocated_header_sha256: hex_digest(&verified.allocated_header),
        volume_identity_sha256: hex_digest(&verified.volume_identity),
        layout_class: "p105-allocated".into(),
        space: document.space,
        created_linux: true,
        replace_following: document.replace_following,
        linux_number: verified.linux.number as u32,
        linux_partuuid: verified.linux.partuuid.clone(),
        linux_virtual_begin: verified.linux.virtual_begin,
        linux_virtual_end: verified.linux.virtual_end,
        linux_physical_begin: verified.linux.physical_begin,
        chunk_bytes: verified.linux.chunk_bytes,
        linux_bytes: verified.linux.bytes,
        mapped_chunks: verified.linux.mapped_chunks,
    };
    Ok(CollectedTicket { binding, verified })
}

/// Reopens the protected R1.4 ticket for a later recovery or install phase.
/// The durable binding, reviewed HFS plan and ticket bytes must still name the
/// same exact allocated P105 layout.
pub fn reopen_ticket(
    records_directory: &Path,
    binding: &TicketBinding,
    reviewed_plan: &PlanBinding,
    target: &TargetBinding,
) -> Result<VerifiedP105Ticket> {
    validate_target(target)?;
    require_sha(&reviewed_plan.plan_id, "reviewed iOS plan")?;
    if binding.resize_plan_id != reviewed_plan.plan_id
        || binding.layout_class != "p105-allocated"
        || binding.space != "linux"
        || !binding.created_linux
        || binding.replace_following
    {
        return Err(format_error(
            "the retained ticket is not the reviewed allocated P105 policy",
        ));
    }
    let (verified, document) = open_verified_ticket(
        records_directory,
        &binding.recovery_plan_id,
        &binding.resize_plan_id,
        &binding.ticket_sha256,
        &binding.layout_sha256,
        target,
    )?;
    if document.space != binding.space || document.replace_following != binding.replace_following {
        return Err(format_error(
            "the protected ticket policy differs from its durable binding",
        ));
    }
    validate_collected_ticket(
        &CollectedTicket {
            binding: binding.clone(),
            verified: verified.clone(),
        },
        target,
    )?;
    Ok(verified)
}

fn open_verified_ticket(
    records_directory: &Path,
    expected_recovery_plan_id: &str,
    resize_plan_id: &str,
    expected_ticket_sha256: &str,
    expected_material_sha256: &str,
    target: &TargetBinding,
) -> Result<(VerifiedP105Ticket, TicketDocument)> {
    for (digest, name) in [
        (expected_recovery_plan_id, "recovery plan"),
        (resize_plan_id, "reviewed iOS plan"),
        (expected_ticket_sha256, "recovery ticket"),
        (expected_material_sha256, "ticket material"),
    ] {
        require_sha(digest, name)?;
    }
    let expected_path = records_directory
        .join(expected_recovery_plan_id)
        .join(TICKET_NAME);
    let records = open_absolute_directory(records_directory, "records directory")?;
    require_private_directory(&records, "records directory")?;
    let recovery = open_directory_at(
        &records,
        OsStr::new(expected_recovery_plan_id),
        "recovery-plan directory",
    )?;
    require_private_directory(&recovery, "recovery-plan directory")?;
    let raw = read_private_ticket_at(&recovery)?;
    let ticket_sha256 = hex_digest(&raw);
    if ticket_sha256 != expected_ticket_sha256 {
        return Err(format_error(
            "the protected ticket bytes differ from their durable digest",
        ));
    }
    let document = parse_ticket(&raw)?;
    validate_ticket_document(&document, target)?;
    let before_header = decode_exact::<{ lwvm::HEADER_BYTES }>(&document.before, "before header")?;
    let allocated_header = decode_exact::<{ lwvm::HEADER_BYTES }>(&document.after, "after header")?;
    let volume_identity = decode_exact::<12>(&document.volume_identity, "volume identity")?;
    let recovery_plan_id = recovery_plan_id(
        &before_header,
        &allocated_header,
        &volume_identity,
        document.filesystem_bytes,
        document.target_bytes,
    );
    if recovery_plan_id != expected_recovery_plan_id {
        return Err(format_error(
            "the protected ticket recovery plan ID is incorrect",
        ));
    }
    let linux_uuid = deterministic_linux_uuid(resize_plan_id, &target.ecid)?;
    let linux = verify_allocated_headers(&before_header, &allocated_header, &linux_uuid)?;
    let material_sha256 = material_sha256(
        &document,
        &before_header,
        &allocated_header,
        &volume_identity,
        resize_plan_id,
        target,
        linux.mapped_chunks,
    )?;
    if material_sha256 != expected_material_sha256 {
        return Err(format_error(
            "the protected ticket material differs from its durable receipt",
        ));
    }
    Ok((
        VerifiedP105Ticket {
            path: expected_path,
            ticket_sha256,
            material_sha256,
            recovery_plan_id,
            resize_plan_id: resize_plan_id.into(),
            before_header,
            allocated_header,
            volume_identity,
            linux,
        },
        document,
    ))
}

/// Admits the exact count-three to count-four P105 install layout and binds it
/// to the raw Plan payload bytes which the recovery receiver will consume.
/// The caller must retain and send those same bytes.
pub fn admit_p105_install_layout(
    ticket: &CollectedTicket,
    target: &TargetBinding,
    layout: &Layout,
    plan_payload: &[u8],
) -> Result<InstallLayoutBinding> {
    validate_p105_install_preimage(ticket, target, layout)?;
    if plan_payload.is_empty() || plan_payload.len() > 4 << 20 {
        return Err(format_error(
            "the Orchard install Plan payload size is invalid",
        ));
    }
    let plan: Value = serde_json::from_slice(plan_payload).map_err(|error| {
        format_error(format!("the Orchard install Plan is invalid JSON: {error}"))
    })?;
    let object = plan
        .as_object()
        .ok_or_else(|| format_error("the Orchard install Plan is not an object"))?;
    if object.get("version").and_then(Value::as_u64) != Some(install_plan::PLAN_VERSION)
        || object.get("remove").is_none_or(|value| !value.is_null())
        || object.get("installed_evidence").and_then(Value::as_str) != Some("p105-autonomous-v1")
    {
        return Err(format_error(
            "the Orchard install Plan lacks the qualified P105 policy",
        ));
    }
    let plan_text = |member: &str, field: &str| {
        object
            .get(member)
            .and_then(Value::as_object)
            .and_then(|value| value.get(field))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format_error(format!("the Orchard install Plan lacks {member}.{field}")))
    };
    let entry_id = plan_text("entry", "id")?;
    let image_sha256 = plan_text("image", "sha256")?;
    let layer_sha256 = plan_text("layer", "sha256")?;
    require_sha(&image_sha256, "installed image")?;
    require_sha(&layer_sha256, "installed platform layer")?;
    let disk: InstallDiskPlan = plan_member(object, "disk")?;
    let root: InstallRootPlan = plan_member(object, "root")?;
    let boot: InstallBootPlan = plan_member(object, "boot")?;
    let inspected_sha256 = hex_digest(&ticket.verified.allocated_header);
    if disk.path != "/dev/applesftl0"
        || disk.sector != BLOCK_BYTES
        || disk.table != "lwvm"
        || disk.table_sha256 != inspected_sha256
        || disk.table_sha256 != layout.disk.table_sha256
    {
        return Err(format_error(
            "the Orchard install Plan names another LwVM table",
        ));
    }
    let planned_header = decode_hex_header(&disk.header)?;
    let boot_uuid = parse_uuid(&boot.partuuid, "XBOOTLDR partition identity")?;
    let split = lwvm::split_linux_tail(
        &ticket.verified.allocated_header,
        &ticket.verified.allocated_header,
        ticket.verified.linux.number,
        &uuid_text(&boot_uuid),
        install_plan::LWVM_BOOT_BYTES,
        install_plan::MIN_ROOT_BYTES,
    )
    .map_err(|error| format_error(format!("the P105 install split is invalid: {error}")))?;
    if planned_header.as_slice() != split.header.as_slice() {
        return Err(format_error(
            "the Orchard install Plan header differs from the exact P105 split",
        ));
    }
    let [root_extent] = split.root.extents.as_slice() else {
        return Err(format_error("the P105 root is not physically contiguous"));
    };
    let [boot_extent] = split.boot.extents.as_slice() else {
        return Err(format_error(
            "the P105 XBOOTLDR is not physically contiguous",
        ));
    };
    if root.number != split.root.number as u32
        || root.start != root_extent.physical / BLOCK_BYTES
        || root.blocks != split.root.bytes / BLOCK_BYTES
        || root.partuuid != split.root.partuuid
        || root.create
        || !root.split
        || root.fs != "ext4"
        || !canonical_uuid(&root.fs_uuid)
        || root.label.is_empty()
        || root.label.len() > 16
    {
        return Err(format_error("the Orchard install Plan has another root p3"));
    }
    if boot.number != split.boot.number as u32
        || boot.start != boot_extent.physical / BLOCK_BYTES
        || boot.blocks != split.boot.bytes / BLOCK_BYTES
        || boot.partuuid != split.boot.partuuid
        || !boot.create
        || !canonical_fat_uuid(&boot.fs_uuid)
    {
        return Err(format_error(
            "the Orchard install Plan has another XBOOTLDR p4",
        ));
    }
    let planned = lwvm::parse(&planned_header, &planned_header, Some(CAPACITY_BYTES))
        .map_err(|error| format_error(format!("the planned P105 table is invalid: {error}")))?;
    if planned.partitions.len() != 4 {
        return Err(format_error(
            "the Orchard install Plan does not produce a count-four LwVM table",
        ));
    }

    Ok(InstallLayoutBinding {
        installed_evidence: "p105-autonomous-v1".into(),
        plan_sha256: hex_digest(plan_payload),
        entry_id,
        image_sha256,
        layer_sha256,
        hfs_plan_id: ticket.verified.resize_plan_id.clone(),
        recovery_plan_id: ticket.verified.recovery_plan_id.clone(),
        ticket_sha256: ticket.verified.ticket_sha256.clone(),
        ticket_layout_sha256: ticket.verified.material_sha256.clone(),
        before_header_sha256: hex_digest(&ticket.verified.before_header),
        allocated_header_sha256: inspected_sha256.clone(),
        volume_identity_sha256: hex_digest(&ticket.verified.volume_identity),
        root_split: true,
        table: InstallTableBinding {
            path: disk.path,
            kind: disk.table,
            sector_bytes: disk.sector,
            media_bytes: CAPACITY_BYTES,
            chunk_bytes: ticket.verified.linux.chunk_bytes,
            inspected_header_sha256: inspected_sha256,
            planned_header_sha256: hex_digest(&planned_header),
            inspected_entries: 3,
            planned_entries: 4,
        },
        root: InstallPartitionBinding {
            number: split.root.number as u32,
            name: split.root.name,
            kind: split.root.kind,
            partuuid: split.root.partuuid,
            virtual_begin: split.root.begin,
            virtual_end: split.root.end,
            physical_begin: root_extent.physical,
            bytes: split.root.bytes,
            start_blocks: root.start,
            blocks: root.blocks,
            attributes: split.root.attributes,
            create: root.create,
            filesystem: root.fs,
            filesystem_uuid: root.fs_uuid,
            label: root.label,
        },
        boot: InstallPartitionBinding {
            number: split.boot.number as u32,
            name: split.boot.name,
            kind: split.boot.kind,
            partuuid: split.boot.partuuid,
            virtual_begin: split.boot.begin,
            virtual_end: split.boot.end,
            physical_begin: boot_extent.physical,
            bytes: split.boot.bytes,
            start_blocks: boot.start,
            blocks: boot.blocks,
            attributes: split.boot.attributes,
            create: boot.create,
            filesystem: "vfat".into(),
            filesystem_uuid: boot.fs_uuid,
            label: String::new(),
        },
    })
}

/// Admits the live count-three P105 table before the receiver accepts its
/// count-four install Plan. This is read-only and binds the complete inspect
/// result to the retained allocated-ticket bytes.
pub fn validate_p105_install_preimage(
    ticket: &CollectedTicket,
    target: &TargetBinding,
    layout: &Layout,
) -> Result<()> {
    validate_target(target)?;
    validate_collected_ticket(ticket, target)?;
    validate_live_install_layout(ticket, layout)
}

fn validate_collected_ticket(ticket: &CollectedTicket, target: &TargetBinding) -> Result<()> {
    let verified = &ticket.verified;
    let binding = &ticket.binding;
    let linux_uuid = deterministic_linux_uuid(&verified.resize_plan_id, &target.ecid)?;
    let linux = verify_allocated_headers(
        &verified.before_header,
        &verified.allocated_header,
        &linux_uuid,
    )?;
    let recovery_id = recovery_plan_id(
        &verified.before_header,
        &verified.allocated_header,
        &verified.volume_identity,
        DATA_TARGET_BYTES,
        DATA_TARGET_BYTES,
    );
    if linux != verified.linux
        || recovery_id != verified.recovery_plan_id
        || binding.ticket_sha256 != verified.ticket_sha256
        || binding.layout_sha256 != verified.material_sha256
        || binding.resize_plan_id != verified.resize_plan_id
        || binding.recovery_plan_id != verified.recovery_plan_id
        || binding.before_header_sha256 != hex_digest(&verified.before_header)
        || binding.allocated_header_sha256 != hex_digest(&verified.allocated_header)
        || binding.volume_identity_sha256 != hex_digest(&verified.volume_identity)
        || binding.linux_number != verified.linux.number as u32
        || binding.linux_partuuid != verified.linux.partuuid
        || binding.linux_virtual_begin != verified.linux.virtual_begin
        || binding.linux_virtual_end != verified.linux.virtual_end
        || binding.linux_physical_begin != verified.linux.physical_begin
        || binding.chunk_bytes != verified.linux.chunk_bytes
        || binding.linux_bytes != verified.linux.bytes
        || binding.mapped_chunks != verified.linux.mapped_chunks
    {
        return Err(format_error(
            "the install ticket differs from its verified P105 material",
        ));
    }
    Ok(())
}

fn validate_live_install_layout(ticket: &CollectedTicket, layout: &Layout) -> Result<()> {
    if layout.disk.path != "/dev/applesftl0"
        || layout.disk.sector != BLOCK_BYTES
        || layout.disk.bytes != CAPACITY_BYTES
        || layout.disk.table.as_deref() != Some("lwvm")
        || layout.disk.entries != Some(3)
        || layout.disk.chunk_bytes != Some(CHUNK_BYTES)
        || layout.disk.table_sha256 != hex_digest(&ticket.verified.allocated_header)
        || layout.disk.header.as_deref() != Some(ticket.verified.allocated_header.as_slice())
    {
        return Err(format_error(
            "the live install table differs from the allocated P105 ticket",
        ));
    }
    let snapshot = lwvm::parse(
        &ticket.verified.allocated_header,
        &ticket.verified.allocated_header,
        Some(CAPACITY_BYTES),
    )
    .map_err(|error| format_error(format!("the allocated P105 table is invalid: {error}")))?;
    if layout.partitions.len() != snapshot.partitions.len() {
        return Err(format_error("the live P105 partition count is invalid"));
    }
    for source in &snapshot.partitions {
        let [extent] = source.extents.as_slice() else {
            return Err(format_error("a live P105 partition is not contiguous"));
        };
        let Some(partition) = layout
            .partitions
            .iter()
            .find(|partition| partition.number == source.number as u64)
        else {
            return Err(format_error("the live P105 layout omits a partition"));
        };
        if partition.start != extent.physical / BLOCK_BYTES
            || partition.blocks != source.bytes / BLOCK_BYTES
            || partition.name != source.name
            || partition.kind != source.kind
            || partition.partuuid != source.partuuid
            || partition.attributes != source.attributes
        {
            return Err(format_error(
                "a live P105 partition differs from its allocated header",
            ));
        }
    }
    let target = install_plan::choose(layout)?;
    if target.start != ticket.verified.linux.physical_begin / BLOCK_BYTES
        || target.blocks != ticket.verified.linux.bytes / BLOCK_BYTES
        || target.creates_boot
        || !matches!(
            &target.kind,
            install_plan::Kind::Replace(partition)
                if partition.number == 3 && partition.partuuid == ticket.verified.linux.partuuid
        )
    {
        return Err(format_error(
            "the installer did not select the allocated P105 Linux p3",
        ));
    }
    Ok(())
}

fn plan_member<T: for<'de> Deserialize<'de>>(
    object: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<T> {
    serde_json::from_value(
        object
            .get(name)
            .cloned()
            .ok_or_else(|| format_error(format!("the Orchard install Plan has no {name}")))?,
    )
    .map_err(|error| {
        format_error(format!(
            "the Orchard install Plan {name} is invalid: {error}"
        ))
    })
}

fn decode_hex_header(value: &str) -> Result<[u8; lwvm::HEADER_BYTES]> {
    if value.len() != lwvm::HEADER_BYTES * 2 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(format_error(
            "the Orchard install Plan header is not canonical hex",
        ));
    }
    let mut header = [0u8; lwvm::HEADER_BYTES];
    for (index, byte) in header.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| format_error("the Orchard install Plan header is invalid"))?;
    }
    if header
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        != value
    {
        return Err(format_error(
            "the Orchard install Plan header is not lowercase hex",
        ));
    }
    Ok(header)
}

fn parse_uuid(value: &str, name: &str) -> Result<[u8; 16]> {
    if !canonical_uuid(value) {
        return Err(format_error(format!("the {name} is not a canonical UUID")));
    }
    let hex: String = value
        .chars()
        .filter(|character| *character != '-')
        .collect();
    let mut bytes = [0u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16)
            .map_err(|_| format_error(format!("the {name} is invalid")))?;
    }
    Ok(bytes)
}

fn canonical_fat_uuid(value: &str) -> bool {
    value.len() == 8
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn operation_name(operation: &DriverRequest) -> &'static str {
    match operation {
        DriverRequest::IosPrepare { .. } => "ios-prepare",
        DriverRequest::IosPlan { .. } => "ios-plan",
        DriverRequest::IosShrink { .. } => "ios-shrink",
        DriverRequest::IosCollectTicket { .. } => "ios-collect-ticket",
        DriverRequest::NativeProve { .. } => "native-prove",
        DriverRequest::LinuxPreflight { .. } => "linux-preflight",
        DriverRequest::LinuxApply { .. } => "linux-apply",
        DriverRequest::IosVerify { .. } => "ios-verify",
        DriverRequest::Status { .. } => "status",
    }
}

fn validate_context(context: &RequestContext) -> Result<()> {
    validate_target(&context.target)?;
    if !canonical_uuid(&context.run_id) {
        return Err(format_error("the resize run ID is not a canonical UUID"));
    }
    if !context.records_directory.is_absolute() {
        return Err(format_error("the resize records directory is not absolute"));
    }
    Ok(())
}

fn validate_target(target: &TargetBinding) -> Result<()> {
    if target.board != "p105"
        || target.hardware_model != "p105ap"
        || target.product != "iPad2,5"
        || target.ios_build != "13G36"
        || target.capacity_bytes != CAPACITY_BYTES
        || !canonical_ecid(&target.ecid)
    {
        return Err(format_error(
            "the resize target is not the qualified P105 configuration",
        ));
    }
    Ok(())
}

fn request_target(target: &TargetBinding) -> Value {
    json!({
        "board": target.board,
        "build": target.ios_build,
        "capacity_bytes": target.capacity_bytes,
        "ecid": target.ecid,
        "product": target.product,
    })
}

fn add_environment_and_ssh(
    request: &mut serde_json::Map<String, Value>,
    environment: &str,
    ssh: &Ssh,
) -> Result<()> {
    if !safe_alias(&ssh.alias) || !ssh.config.is_absolute() {
        return Err(format_error("the resize SSH transport is invalid"));
    }
    request.insert("environment".into(), Value::String(environment.into()));
    request.insert(
        "ssh".into(),
        json!({
            "alias": ssh.alias,
            "config": path_text(&ssh.config, "SSH config")?,
        }),
    );
    Ok(())
}

fn add_ios_policy(request: &mut serde_json::Map<String, Value>) {
    request.insert("target_bytes".into(), json!(DATA_TARGET_BYTES));
    request.insert(
        "ticket_policy".into(),
        json!({"space": "linux", "replace_following": false}),
    );
}

fn add_ticket(request: &mut serde_json::Map<String, Value>, ticket: &Path) -> Result<()> {
    if !ticket.is_absolute() {
        return Err(format_error("the recovery ticket path is not absolute"));
    }
    request.insert(
        "ticket".into(),
        Value::String(path_text(ticket, "recovery ticket")?),
    );
    Ok(())
}

fn path_text(path: &Path, name: &str) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format_error(format!("the {name} path is not UTF-8")))
}

fn require_read_only_terminal(terminal: &Terminal, operation: &str, status: &str) -> Result<()> {
    require_sha(&terminal.receipt_sha256, "driver terminal receipt")?;
    require_sha(
        terminal
            .ssh_config_sha256
            .as_deref()
            .ok_or_else(|| format_error("the read-only terminal has no SSH config receipt"))?,
        "driver SSH config",
    )?;
    if terminal.operation != operation
        || terminal.status != status
        || terminal.mutation_count != 0
        || terminal.dispatch_state != "not-started"
        || terminal.intent_receipt_sha256.is_some()
        || terminal.dispatch_intent_sha256.is_some()
        || terminal.ledger_key.is_some()
        || terminal.needs_action.is_some()
    {
        return Err(format_error(
            "the read-only driver terminal has inconsistent evidence",
        ));
    }
    Ok(())
}

fn mutation_evidence(terminal: &Terminal) -> Result<DriverMutationEvidence> {
    require_sha(
        terminal
            .plan_id
            .as_deref()
            .ok_or_else(|| format_error("the mutation terminal has no plan ID"))?,
        "mutation plan",
    )?;
    require_sha(
        terminal
            .dispatch_intent_sha256
            .as_deref()
            .ok_or_else(|| format_error("the mutation terminal has no dispatch intent"))?,
        "mutation dispatch intent",
    )?;
    let ledger_key = terminal
        .ledger_key
        .clone()
        .ok_or_else(|| format_error("the mutation terminal has no ledger key"))?;
    require_sha(&ledger_key, "mutation ledger key")?;
    let terminal_receipt_sha256 = match terminal.dispatch_state.as_str() {
        "not-started"
            if terminal.mutation_count == 0 && terminal.intent_receipt_sha256.is_none() =>
        {
            None
        }
        "possible" if terminal.mutation_count == 1 => None,
        "reported" if terminal.mutation_count == 1 => Some(terminal.receipt_sha256.clone()),
        "replayed" if terminal.mutation_count == 1 => {
            let replay: ReplayResult = serde_json::from_value(
                terminal
                    .result
                    .clone()
                    .ok_or_else(|| format_error("the replay terminal has no ledger result"))?,
            )
            .map_err(|error| format_error(format!("the replay terminal is invalid: {error}")))?;
            require_sha(&replay.ledger_receipt_sha256, "replayed ledger receipt")?;
            if !matches!(
                replay.ledger_status.as_str(),
                "ok" | "needs-action" | "blocked-inspection" | "failed"
            ) || replay.ledger_status != terminal.status
            {
                return Err(format_error(
                    "the replay terminal has an invalid ledger status",
                ));
            }
            Some(replay.ledger_receipt_sha256)
        }
        _ => {
            return Err(format_error(
                "the mutation terminal dispatch evidence is invalid",
            ))
        }
    };
    if let Some(receipt) = &terminal.intent_receipt_sha256 {
        require_sha(receipt, "mutation intent receipt")?;
    }
    if terminal.mutation_count == 1 && terminal.intent_receipt_sha256.is_none() {
        return Err(format_error(
            "the dispatched mutation has no durable intent receipt",
        ));
    }
    Ok(DriverMutationEvidence {
        mutation_count: terminal.mutation_count,
        ledger_key,
        intent_receipt_sha256: terminal.intent_receipt_sha256.clone(),
        terminal_receipt_sha256,
    })
}

fn completed_mutation(evidence: &DriverMutationEvidence) -> bool {
    evidence.mutation_count == 1
        && evidence.intent_receipt_sha256.is_some()
        && evidence.terminal_receipt_sha256.is_some()
}

fn validate_collect_result(
    result: &CollectResult,
    reviewed_plan_id: &str,
    target: &TargetBinding,
) -> Result<()> {
    for (digest, name) in [
        (&result.ticket_sha256, "collected ticket"),
        (&result.recovery_plan_id, "recovery plan"),
        (&result.material_sha256, "ticket material"),
    ] {
        require_sha(digest, name)?;
    }
    if result.kind != COLLECT_KIND
        || result.schema != 1
        || result.ticket_kind != TICKET_KIND
        || result.product != target.product
        || result.build != target.ios_build
        || result.resize_plan_id != reviewed_plan_id
        || result.source != "recovery-ticket-bound"
        || !policy_is_allocated(&result.ticket_policy)
        || result.identity.schema_version != 1
        || result.identity.scope != "device_identity"
        || result.identity.product_type != target.product
        || result.identity.build_version != target.ios_build
        || result.identity.ecid != target.ecid
    {
        return Err(format_error(
            "the collected-ticket result names another target or policy",
        ));
    }
    validate_completed_resize(&result.operation, reviewed_plan_id, false)?;
    validate_completed_resize(&result.acknowledgement, reviewed_plan_id, true)
}

fn validate_completed_resize(
    status: &CompletedResizeStatus,
    plan_id: &str,
    acknowledged: bool,
) -> Result<()> {
    let valid_step = match status.step_number {
        None => status.previous_step_seconds.is_none() && status.step_data_budget_bytes.is_none(),
        Some(step) => {
            (1..=u16::MAX.into()).contains(&step)
                && (step > 1) == status.previous_step_seconds.is_some()
                && status
                    .previous_step_seconds
                    .is_none_or(|seconds| seconds <= u16::MAX.into())
                && status.step_data_budget_bytes.is_none_or(|bytes| {
                    bytes > 0
                        && bytes % (1 << 20) == 0
                        && bytes <= u64::from(0x7fff_u16) * (1 << 20)
                })
        }
    };
    if status.schema_version != 1
        || status.protocol != 2
        || status.state != "mounted_resize_verified"
        || status.plan_id != plan_id
        || status.worker_pid != 0
        || status.before_bytes <= DATA_TARGET_BYTES
        || status.target_bytes != DATA_TARGET_BYTES
        || status.observed_bytes != DATA_TARGET_BYTES
        || status.step_bytes != DATA_TARGET_BYTES
        || status.record_time == 0
        || status.kernel_errno != 0
        || status.can_stop
        || status.stop_requested
        || (acknowledged && !status.acknowledged)
        || !valid_step
    {
        return Err(format_error(
            "the collected ticket lacks the completed reviewed iOS resize",
        ));
    }
    Ok(())
}

fn valid_mounted_geometry(inspection: &MountedGeometry, plan: &PlanDocument) -> bool {
    inspection.schema_version == 1
        && inspection.scope == "mounted_geometry"
        && inspection.product_type == "iPad2,5"
        && inspection.build_version == "13G36"
        && inspection.system.bsd_name == "disk0s1s1"
        && inspection.data.bsd_name == "disk0s1s2"
        && inspection.system.bsd_name != inspection.data.bsd_name
        && valid_mounted_volume(&inspection.system)
        && valid_mounted_volume(&inspection.data)
        && inspection.data.filesystem_bytes == plan.filesystem_bytes
        && inspection.data.provider_bytes == plan.provider_bytes
}

fn valid_mounted_volume(volume: &MountedVolume) -> bool {
    volume.filesystem_type == "hfs"
        && volume.block_bytes == BLOCK_BYTES
        && volume.filesystem_bytes > 0
        && volume.filesystem_available_bytes <= volume.filesystem_free_bytes
        && volume.filesystem_free_bytes <= volume.filesystem_bytes
        && volume.filesystem_bytes <= volume.provider_bytes
        && [
            volume.filesystem_available_bytes,
            volume.filesystem_free_bytes,
            volume.filesystem_bytes,
            volume.provider_bytes,
        ]
        .into_iter()
        .all(|bytes| bytes % BLOCK_BYTES == 0)
}

fn open_absolute_directory(path: &Path, name: &str) -> Result<File> {
    if !path.is_absolute() {
        return Err(format_error(format!("the {name} is not absolute")));
    }
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open("/")
        .map_err(|error| Error::from(error).context("open filesystem root"))?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(component) => {
                directory = open_directory_at(&directory, component, name)?;
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(format_error(format!(
                    "the {name} has a non-canonical path component"
                )))
            }
        }
    }
    Ok(directory)
}

fn open_directory_at(parent: &File, name: &OsStr, context: &str) -> Result<File> {
    open_file_at(
        parent,
        name,
        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        context,
    )
}

fn open_file_at(parent: &File, name: &OsStr, flags: libc::c_int, context: &str) -> Result<File> {
    let name = CString::new(name.as_bytes())
        .map_err(|_| format_error(format!("the {context} name contains NUL")))?;
    // SAFETY: `name` is NUL-terminated, `parent` remains open for this call,
    // and the returned descriptor is transferred immediately into `File`.
    let descriptor = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if descriptor < 0 {
        return Err(Error::from(std::io::Error::last_os_error()).context(format!("open {context}")));
    }
    // SAFETY: `openat` returned a fresh descriptor owned by this function.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

fn require_private_directory(directory: &File, name: &str) -> Result<()> {
    let metadata = directory
        .metadata()
        .map_err(|error| Error::from(error).context(format!("inspect {name}")))?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o7777 != 0o700
    {
        return Err(Error::new(
            Code::Refused,
            format!("the {name} is not a current-user mode-0700 directory"),
        ));
    }
    Ok(())
}

fn read_private_ticket_at(recovery: &File) -> Result<Vec<u8>> {
    let mut file = open_file_at(
        recovery,
        OsStr::new(TICKET_NAME),
        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        "collected recovery ticket",
    )?;
    let before = file
        .metadata()
        .map_err(|error| Error::from(error).context("inspect collected recovery ticket"))?;
    if !before.is_file()
        || before.uid() != unsafe { libc::geteuid() }
        || before.permissions().mode() & 0o7777 != 0o400
        || before.nlink() != 1
        || before.len() == 0
        || before.len() > TICKET_LIMIT
    {
        return Err(Error::new(
            Code::Refused,
            "the collected recovery ticket is not an immutable current-user file",
        ));
    }
    let mut raw = Vec::new();
    file.by_ref().take(before.len() + 1).read_to_end(&mut raw)?;
    let after = file
        .metadata()
        .map_err(|error| Error::from(error).context("reinspect collected recovery ticket"))?;
    if raw.len() as u64 != before.len() || file_identity(&before) != file_identity(&after) {
        return Err(Error::new(
            Code::Refused,
            "the collected recovery ticket changed while it was read",
        ));
    }
    Ok(raw)
}

fn file_identity(metadata: &fs::Metadata) -> (u64, u64, u64, u32, u32, u64, bool) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.uid(),
        metadata.permissions().mode() & 0o7777,
        metadata.nlink(),
        metadata.is_file(),
    )
}

fn parse_ticket(raw: &[u8]) -> Result<TicketDocument> {
    let document: TicketDocument = serde_json::from_slice(raw)
        .map_err(|error| format_error(format!("the recovery ticket is invalid JSON: {error}")))?;
    let value = serde_json::to_value(&document)
        .map_err(|error| format_error(format!("cannot encode recovery ticket: {error}")))?;
    let mut expected = canonical_bytes(&value)?;
    expected.push(b'\n');
    if raw != expected {
        return Err(format_error("the recovery ticket is not canonical JSON"));
    }
    Ok(document)
}

fn validate_ticket_document(document: &TicketDocument, target: &TargetBinding) -> Result<()> {
    if document.kind != TICKET_KIND
        || document.product != target.product
        || document.build != target.ios_build
        || document.filesystem_bytes != DATA_TARGET_BYTES
        || document.used_bytes != DATA_TARGET_BYTES
        || document.block_bytes != BLOCK_BYTES
        || document.requested_bytes != DATA_TARGET_BYTES
        || document.target_bytes != DATA_TARGET_BYTES
        || document.space != "linux"
        || document.replace_following
    {
        return Err(format_error(
            "the recovery ticket is not the allocated P105 Linux policy",
        ));
    }
    Ok(())
}

fn verify_allocated_headers(
    before: &[u8; lwvm::HEADER_BYTES],
    after: &[u8; lwvm::HEADER_BYTES],
    linux_uuid: &[u8; 16],
) -> Result<LinuxGeometry> {
    let before_snapshot = lwvm::parse(before, before, Some(CAPACITY_BYTES))
        .map_err(|error| format_error(format!("the recovery preimage is invalid LwVM: {error}")))?;
    let after_snapshot = lwvm::parse(after, after, Some(CAPACITY_BYTES))
        .map_err(|error| format_error(format!("the allocated image is invalid LwVM: {error}")))?;
    if before_snapshot.chunk_bytes != CHUNK_BYTES
        || after_snapshot.chunk_bytes != CHUNK_BYTES
        || before_snapshot.partitions.len() != 2
        || after_snapshot.partitions.len() != 3
    {
        return Err(format_error(
            "the recovery ticket is not a count-two to count-three P105 layout",
        ));
    }
    validate_p105_preimage(before)?;
    let expected = allocated_after(before, linux_uuid);
    if after != &expected {
        return Err(format_error(
            "the allocated header differs from the exact P105 Linux transform",
        ));
    }
    let linux = &after_snapshot.partitions[2];
    let mapped_chunks = linux.bytes.div_ceil(after_snapshot.chunk_bytes);
    let [extent] = linux.extents.as_slice() else {
        return Err(format_error(
            "the allocated Linux partition is not physically contiguous",
        ));
    };
    let expected_uuid = uuid_text(linux_uuid);
    if linux.number != 3
        || linux.kind != lwvm::LINUX_TYPE
        || linux.partuuid != expected_uuid
        || linux.begin != LINUX_BEGIN
        || linux.end != DATA_END
        || linux.bytes != LINUX_BYTES
        || linux.attributes != 0
        || linux.name != "Linux"
        || extent.logical != 0
        || extent.physical != 682 * CHUNK_BYTES
        || extent.bytes != LINUX_BYTES
        || mapped_chunks != u64::from(LINUX_CELLS)
    {
        return Err(format_error(
            "the allocated Linux partition geometry is invalid",
        ));
    }
    Ok(LinuxGeometry {
        number: linux.number,
        partuuid: linux.partuuid.clone(),
        virtual_begin: linux.begin,
        virtual_end: linux.end,
        physical_begin: extent.physical,
        bytes: linux.bytes,
        chunk_bytes: after_snapshot.chunk_bytes,
        mapped_chunks: mapped_chunks as u32,
    })
}

fn validate_p105_preimage(before: &[u8; lwvm::HEADER_BYTES]) -> Result<()> {
    if &before[..16] != lwvm::MAGIC.as_slice()
        || before[16..32].iter().all(|byte| *byte == 0)
        || le64(before, 32) != CAPACITY_BYTES
        || le32(before, 40) != 2
        || le32(before, 44) != lwvm::checksum(before)
    {
        return Err(format_error(
            "the recovery ticket lacks the qualified physical P105 preimage",
        ));
    }
    let system_id = &before[SYSTEM_DESCRIPTOR + 16..SYSTEM_DESCRIPTOR + 32];
    let data_id = &before[DATA_DESCRIPTOR + 16..DATA_DESCRIPTOR + 32];
    if &before[SYSTEM_DESCRIPTOR..SYSTEM_DESCRIPTOR + 16] != HFS_TYPE.as_slice()
        || system_id.iter().all(|byte| *byte == 0)
        || descriptor_geometry(before, SYSTEM_DESCRIPTOR) != (SYSTEM_BEGIN, SYSTEM_END, 0)
        || before[SYSTEM_DESCRIPTOR + 56..SYSTEM_DESCRIPTOR + 128] != lwvm_name("System")
        || &before[DATA_DESCRIPTOR..DATA_DESCRIPTOR + 16] != HFS_TYPE.as_slice()
        || data_id.iter().all(|byte| *byte == 0)
        || data_id == system_id
        || descriptor_geometry(before, DATA_DESCRIPTOR) != (SYSTEM_END, DATA_END, 0x3000000000000)
        || before[DATA_DESCRIPTOR + 56..DATA_DESCRIPTOR + 128] != lwvm_name("Data")
        || before[LINUX_DESCRIPTOR..0x600]
            .iter()
            .any(|byte| *byte != 0)
    {
        return Err(format_error(
            "the recovery ticket lacks the qualified P105 descriptors",
        ));
    }
    let whole = CAPACITY_BYTES / CHUNK_BYTES;
    for slot in 0..1024u64 {
        let expected = if slot == 0 {
            0xf000
        } else if slot >= whole {
            0xf3ff
        } else if slot <= 41 {
            (slot - 1) as u16
        } else if slot <= 946 {
            0x1000 | (slot - 42) as u16
        } else {
            0xf111
        };
        if map_word(before, slot as usize) != expected {
            return Err(format_error(
                "the recovery ticket lacks the qualified P105 ownership map",
            ));
        }
    }
    Ok(())
}

fn allocated_after(
    before: &[u8; lwvm::HEADER_BYTES],
    linux_uuid: &[u8; 16],
) -> [u8; lwvm::HEADER_BYTES] {
    let mut expected = *before;
    expected[40..44].copy_from_slice(&3u32.to_le_bytes());
    expected[DATA_DESCRIPTOR + 40..DATA_DESCRIPTOR + 48]
        .copy_from_slice(&LINUX_BEGIN.to_le_bytes());
    expected[LINUX_DESCRIPTOR..LINUX_DESCRIPTOR + 16].copy_from_slice(&LINUX_TYPE);
    expected[LINUX_DESCRIPTOR + 16..LINUX_DESCRIPTOR + 32].copy_from_slice(linux_uuid);
    expected[LINUX_DESCRIPTOR + 32..LINUX_DESCRIPTOR + 40]
        .copy_from_slice(&LINUX_BEGIN.to_le_bytes());
    expected[LINUX_DESCRIPTOR + 40..LINUX_DESCRIPTOR + 48].copy_from_slice(&DATA_END.to_le_bytes());
    expected[LINUX_DESCRIPTOR + 48..LINUX_DESCRIPTOR + 56].fill(0);
    expected[LINUX_DESCRIPTOR + 56..LINUX_DESCRIPTOR + 128].copy_from_slice(&lwvm_name("Linux"));
    for slot in 682..947usize {
        let logical = (slot - 682) as u16;
        expected[MAP + slot * 2..MAP + slot * 2 + 2]
            .copy_from_slice(&(0x2000 | logical).to_le_bytes());
    }
    expected[44..48].fill(0);
    let checksum = lwvm::checksum(&expected);
    expected[44..48].copy_from_slice(&checksum.to_le_bytes());
    expected
}

fn material_sha256(
    document: &TicketDocument,
    before: &[u8; lwvm::HEADER_BYTES],
    after: &[u8; lwvm::HEADER_BYTES],
    volume_identity: &[u8; 12],
    resize_plan_id: &str,
    target: &TargetBinding,
    mapped_chunks: u32,
) -> Result<String> {
    let value = json!({
        "afterHex": hex(after),
        "beforeHex": hex(before),
        "blockBytes": document.block_bytes,
        "build": document.build,
        "ecid": target.ecid,
        "filesystemBytes": document.filesystem_bytes,
        "linuxBytes": LINUX_BYTES,
        "mappedChunks": mapped_chunks,
        "product": document.product,
        "replaceFollowing": document.replace_following,
        "requestedBytes": document.requested_bytes,
        "resizePlanID": resize_plan_id,
        "schemaVersion": 1,
        "scope": "recovery_ticket_material",
        "space": document.space,
        "targetBytes": document.target_bytes,
        "usedBytes": document.used_bytes,
        "volumeIdentityHex": hex(volume_identity),
    });
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn recovery_plan_id(
    before: &[u8; lwvm::HEADER_BYTES],
    after: &[u8; lwvm::HEADER_BYTES],
    volume_identity: &[u8; 12],
    filesystem_bytes: u64,
    target_bytes: u64,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"resize-hfs/recovery/1\0");
    digest.update(before);
    digest.update(after);
    digest.update(volume_identity);
    digest.update(filesystem_bytes.to_be_bytes());
    digest.update(target_bytes.to_be_bytes());
    format!("{:x}", digest.finalize())
}

fn deterministic_linux_uuid(plan_id: &str, ecid: &str) -> Result<[u8; 16]> {
    require_sha(plan_id, "reviewed iOS plan")?;
    let suffix = ecid
        .strip_prefix("0x")
        .ok_or_else(|| format_error("the target ECID is not canonical"))?;
    let digest =
        Sha256::digest(format!("resize-hfs/recovery-ticket/1/{plan_id}/{suffix}").as_bytes());
    let mut uuid: [u8; 16] = digest[..16]
        .try_into()
        .expect("SHA-256 has 16 leading bytes");
    uuid[6] = (uuid[6] & 0x0f) | 0x40;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    Ok(uuid)
}

fn decode_exact<const N: usize>(value: &str, name: &str) -> Result<[u8; N]> {
    let decoded = BASE64
        .decode(value)
        .map_err(|_| format_error(format!("the recovery ticket {name} is not base64")))?;
    if decoded.len() != N || BASE64.encode(&decoded) != value {
        return Err(format_error(format!(
            "the recovery ticket {name} has a noncanonical encoding",
        )));
    }
    decoded
        .try_into()
        .map_err(|_| format_error(format!("the recovery ticket {name} has the wrong length")))
}

fn descriptor_geometry(header: &[u8], at: usize) -> (u64, u64, u64) {
    (
        le64(header, at + 32),
        le64(header, at + 40),
        le64(header, at + 48),
    )
}

fn lwvm_name(value: &str) -> [u8; 72] {
    let mut name = [0u8; 72];
    for (index, unit) in value.encode_utf16().enumerate() {
        name[index * 2..index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    name
}

fn map_word(header: &[u8], slot: usize) -> u16 {
    u16::from_le_bytes(
        header[MAP + slot * 2..MAP + slot * 2 + 2]
            .try_into()
            .unwrap(),
    )
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn uuid_text(bytes: &[u8; 16]) -> String {
    let value = hex(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &value[..8],
        &value[8..12],
        &value[12..16],
        &value[16..20],
        &value[20..]
    )
}

fn policy_is_allocated(policy: &TicketPolicy) -> bool {
    policy.space == "linux" && !policy.replace_following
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
            values.sort_unstable_by(|left, right| left.0.cmp(&right.0));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.as_bytes().get(8) == Some(&b'-')
        && value.as_bytes().get(13) == Some(&b'-')
        && value.as_bytes().get(18) == Some(&b'-')
        && value.as_bytes().get(23) == Some(&b'-')
        && value.bytes().enumerate().all(|(index, byte)| {
            matches!(index, 8 | 13 | 18 | 23)
                || byte.is_ascii_digit()
                || (b'a'..=b'f').contains(&byte)
        })
}

fn canonical_ecid(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("0x") else {
        return false;
    };
    (8..=16).contains(&hex.len())
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && u64::from_str_radix(hex, 16).is_ok_and(|number| format!("0x{number:x}") == value)
}

fn safe_alias(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'@' | b'-'))
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!("the {name} digest is invalid")));
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanResult {
    inspection: MountedGeometry,
    plan: PlanDocument,
    #[serde(rename = "planID")]
    plan_id: String,
    #[serde(rename = "ticketPolicy")]
    ticket_policy: TicketPolicy,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MountedGeometry {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    scope: String,
    #[serde(rename = "productType")]
    product_type: String,
    #[serde(rename = "buildVersion")]
    build_version: String,
    system: MountedVolume,
    data: MountedVolume,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MountedVolume {
    #[serde(rename = "bsdName")]
    bsd_name: String,
    #[serde(rename = "filesystemType")]
    filesystem_type: String,
    #[serde(rename = "blockBytes")]
    block_bytes: u64,
    #[serde(rename = "filesystemBytes")]
    filesystem_bytes: u64,
    #[serde(rename = "filesystemFreeBytes")]
    filesystem_free_bytes: u64,
    #[serde(rename = "filesystemAvailableBytes")]
    filesystem_available_bytes: u64,
    #[serde(rename = "providerBytes")]
    provider_bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanDocument {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    protocol: u32,
    #[serde(rename = "planID")]
    plan_id: String,
    #[serde(rename = "layoutID")]
    layout_id: String,
    #[serde(rename = "filesystemBytes")]
    filesystem_bytes: u64,
    #[serde(rename = "targetBytes")]
    target_bytes: u64,
    #[serde(rename = "providerBytes")]
    provider_bytes: u64,
    #[serde(rename = "minimumTargetBytes")]
    minimum_target_bytes: u64,
    #[serde(rename = "filesystemAvailableBytes")]
    filesystem_available_bytes: u64,
    #[serde(rename = "applyAvailable")]
    apply_available: bool,
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketPolicy {
    space: String,
    replace_following: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayResult {
    ledger_receipt_sha256: String,
    ledger_status: String,
    #[serde(rename = "ledger_result")]
    _ledger_result: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectResult {
    kind: String,
    schema: u32,
    path: String,
    #[serde(rename = "ticketSHA256")]
    ticket_sha256: String,
    #[serde(rename = "recoveryPlanID")]
    recovery_plan_id: String,
    #[serde(rename = "ticketKind")]
    ticket_kind: String,
    product: String,
    build: String,
    #[serde(rename = "resizePlanID")]
    resize_plan_id: String,
    identity: BoundIdentity,
    operation: CompletedResizeStatus,
    acknowledgement: CompletedResizeStatus,
    #[serde(rename = "ticketPolicy")]
    ticket_policy: TicketPolicy,
    #[serde(rename = "materialSHA256")]
    material_sha256: String,
    source: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundIdentity {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    scope: String,
    #[serde(rename = "productType")]
    product_type: String,
    #[serde(rename = "buildVersion")]
    build_version: String,
    ecid: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletedResizeStatus {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    protocol: u32,
    state: String,
    #[serde(rename = "planID")]
    plan_id: String,
    #[serde(rename = "workerPID")]
    worker_pid: u64,
    #[serde(rename = "beforeBytes")]
    before_bytes: u64,
    #[serde(rename = "targetBytes")]
    target_bytes: u64,
    #[serde(rename = "observedBytes")]
    observed_bytes: u64,
    #[serde(rename = "stepBytes")]
    step_bytes: u64,
    #[serde(rename = "recordTime")]
    record_time: u64,
    #[serde(rename = "kernelErrno")]
    kernel_errno: i64,
    #[serde(rename = "canStop")]
    can_stop: bool,
    #[serde(rename = "stopRequested")]
    stop_requested: bool,
    acknowledged: bool,
    #[serde(rename = "stepNumber")]
    step_number: Option<u32>,
    #[serde(rename = "previousStepSeconds")]
    previous_step_seconds: Option<u32>,
    #[serde(rename = "stepDataBudgetBytes")]
    step_data_budget_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketDocument {
    kind: String,
    product: String,
    build: String,
    before: String,
    after: String,
    #[serde(rename = "volumeIdentity")]
    volume_identity: String,
    #[serde(rename = "filesystemBytes")]
    filesystem_bytes: u64,
    #[serde(rename = "usedBytes")]
    used_bytes: u64,
    #[serde(rename = "blockBytes")]
    block_bytes: u64,
    #[serde(rename = "requestedBytes")]
    requested_bytes: u64,
    #[serde(rename = "targetBytes")]
    target_bytes: u64,
    space: String,
    #[serde(rename = "replaceFollowing")]
    replace_following: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    const PLAN_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const FINAL_R14_TICKET: &[u8] = include_bytes!("fixtures/p105-r14-allocated-ticket.json");
    const FINAL_R14_BEFORE_LWVM: &[u8] = include_bytes!("fixtures/p105-r14-before-lwvm.b64");
    const FINAL_R14_ALLOCATED_LWVM: &[u8] = include_bytes!("fixtures/p105-r14-allocated-lwvm.b64");

    fn target() -> TargetBinding {
        TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0xaaaabbbbccc".into(),
            capacity_bytes: CAPACITY_BYTES,
        }
    }

    fn ssh() -> Ssh {
        Ssh {
            alias: "p105-ios".into(),
            config: PathBuf::from("/private/tmp/p105-ssh-config"),
        }
    }

    fn context() -> RequestContext {
        RequestContext {
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: target(),
            records_directory: PathBuf::from("/private/tmp/p105-resize-records"),
        }
    }

    #[test]
    fn requests_have_the_exact_operation_fields() {
        let ticket = PathBuf::from("/private/tmp/ResizeHFS-Recovery.json");
        let operations = vec![
            DriverRequest::IosPrepare { ssh: ssh() },
            DriverRequest::IosPlan { ssh: ssh() },
            DriverRequest::IosShrink {
                ssh: ssh(),
                plan_id: PLAN_ID.into(),
                dispatch_intent_sha256: A.into(),
            },
            DriverRequest::IosCollectTicket {
                ssh: ssh(),
                plan_id: PLAN_ID.into(),
            },
            DriverRequest::NativeProve {
                ssh: ssh(),
                ticket: ticket.clone(),
            },
            DriverRequest::LinuxPreflight {
                ssh: ssh(),
                ticket: ticket.clone(),
            },
            DriverRequest::LinuxApply {
                ssh: ssh(),
                ticket: ticket.clone(),
                plan_id: C.into(),
                dispatch_intent_sha256: A.into(),
            },
            DriverRequest::IosVerify {
                ssh: ssh(),
                ticket: ticket.clone(),
            },
            DriverRequest::Status {
                target: StatusTarget::IosShrink { ssh: ssh() },
                plan_id: PLAN_ID.into(),
                dispatch_intent_sha256: A.into(),
            },
            DriverRequest::Status {
                target: StatusTarget::LinuxApply { ssh: ssh(), ticket },
                plan_id: C.into(),
                dispatch_intent_sha256: A.into(),
            },
        ];
        let made: Vec<Value> = operations
            .iter()
            .map(|operation| request(&context(), operation).unwrap())
            .collect();
        assert_eq!(
            made.iter()
                .map(|value| value["operation"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "ios-prepare",
                "ios-plan",
                "ios-shrink",
                "ios-collect-ticket",
                "native-prove",
                "linux-preflight",
                "linux-apply",
                "ios-verify",
                "status",
                "status",
            ]
        );
        for (index, value) in made.iter().enumerate() {
            let keys: std::collections::BTreeSet<_> = value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            let mut expected = std::collections::BTreeSet::from([
                "environment",
                "operation",
                "protocol",
                "records_directory",
                "run_id",
                "ssh",
                "target",
            ]);
            match index {
                1 => expected.extend(["target_bytes", "ticket_policy"]),
                2 => expected.extend([
                    "dispatch_intent_sha256",
                    "plan_id",
                    "target_bytes",
                    "ticket_policy",
                ]),
                3 => expected.extend(["plan_id", "target_bytes", "ticket_policy"]),
                4 | 5 | 7 => {
                    expected.insert("ticket");
                }
                6 | 9 => expected.extend(["dispatch_intent_sha256", "plan_id", "ticket"]),
                8 => expected.extend(["dispatch_intent_sha256", "plan_id"]),
                _ => {}
            }
            assert_eq!(keys, expected, "request {index}");
        }
        assert_eq!(made[0]["environment"], "ios");
        assert_eq!(made[4]["environment"], "native");
        assert_eq!(made[5]["environment"], "linux");
        assert_eq!(
            made[1]["ticket_policy"],
            json!({"space": "linux", "replace_following": false})
        );
    }

    #[test]
    fn requests_reject_unqualified_identity_and_paths() {
        let mut bad = context();
        bad.target.capacity_bytes -= 1;
        assert!(request(&bad, &DriverRequest::IosPrepare { ssh: ssh() }).is_err());
        let mut bad = context();
        bad.run_id = "not-a-uuid".into();
        assert!(request(&bad, &DriverRequest::IosPrepare { ssh: ssh() }).is_err());
        assert!(request(
            &context(),
            &DriverRequest::NativeProve {
                ssh: ssh(),
                ticket: PathBuf::from("relative-ticket"),
            }
        )
        .is_err());
    }

    fn plan_terminal() -> Terminal {
        Terminal {
            run_id: context().run_id,
            operation: "ios-plan".into(),
            status: "ok".into(),
            target: request_target(&target()),
            plan_id: Some(PLAN_ID.into()),
            ticket_sha256: None,
            ssh_config_sha256: Some(A.into()),
            observed_identity: Some(
                json!({"environment": "ios", "source": "IODeviceTree:/chosen", "ecid": target().ecid}),
            ),
            intent_receipt_sha256: None,
            dispatch_intent_sha256: None,
            ledger_key: None,
            mutation_count: 0,
            dispatch_state: "not-started".into(),
            needs_action: None,
            result: Some(json!({
                "inspection": mounted_inspection(),
                "plan": {
                    "schemaVersion": 1,
                    "protocol": 2,
                    "planID": PLAN_ID,
                    "layoutID": C,
                    "filesystemBytes": 60_701_716_480u64,
                    "targetBytes": DATA_TARGET_BYTES,
                    "providerBytes": 60_701_716_480u64,
                    "minimumTargetBytes": 30u64 << 30,
                    "filesystemAvailableBytes": 10u64 << 30,
                    "applyAvailable": true,
                    "reason": "",
                },
                "planID": PLAN_ID,
                "ticketPolicy": {"space": "linux", "replace_following": false},
            })),
            message: None,
            receipt_sha256: A.into(),
        }
    }

    fn mounted_inspection() -> Value {
        json!({
            "schemaVersion": 1,
            "scope": "mounted_geometry",
            "productType": "iPad2,5",
            "buildVersion": "13G36",
            "system": {
                "bsdName": "disk0s1s1",
                "filesystemType": "hfs",
                "blockBytes": BLOCK_BYTES,
                "filesystemBytes": 2u64 << 30,
                "filesystemFreeBytes": 1u64 << 30,
                "filesystemAvailableBytes": 1u64 << 30,
                "providerBytes": 2u64 << 30,
            },
            "data": {
                "bsdName": "disk0s1s2",
                "filesystemType": "hfs",
                "blockBytes": BLOCK_BYTES,
                "filesystemBytes": 60_701_716_480u64,
                "filesystemFreeBytes": 15u64 << 30,
                "filesystemAvailableBytes": 10u64 << 30,
                "providerBytes": 60_701_716_480u64,
            },
        })
    }

    #[test]
    fn plan_terminal_is_converted_strictly() {
        let binding = plan_binding(&plan_terminal()).unwrap();
        assert_eq!(binding.plan_id, PLAN_ID);
        assert_eq!(binding.receipt_sha256, A);

        let mut changed = plan_terminal();
        changed.result.as_mut().unwrap()["plan"]["applyAvailable"] = Value::Bool(false);
        assert!(plan_binding(&changed).is_err());
        let mut extra = plan_terminal();
        extra.result.as_mut().unwrap()["extra"] = Value::Bool(true);
        assert!(plan_binding(&extra).is_err());

        let mut incomplete = plan_terminal();
        incomplete.result.as_mut().unwrap()["inspection"] =
            json!({"productType": "iPad2,5", "buildVersion": "13G36"});
        assert!(plan_binding(&incomplete).is_err());

        let mut aliased = plan_terminal();
        aliased.result.as_mut().unwrap()["inspection"]["data"]["bsdName"] =
            Value::String("disk0s1s1".into());
        assert!(plan_binding(&aliased).is_err());

        let mut changed_geometry = plan_terminal();
        changed_geometry.result.as_mut().unwrap()["inspection"]["data"]
            ["filesystemAvailableBytes"] = json!(9u64 << 30);
        plan_binding(&changed_geometry).unwrap();

        let mut invalid_available = plan_terminal();
        invalid_available.result.as_mut().unwrap()["inspection"]["data"]
            ["filesystemAvailableBytes"] = json!((15u64 << 30) + 1);
        assert!(plan_binding(&invalid_available).is_err());
    }

    fn identity() -> IdentityBinding {
        IdentityBinding {
            boot_sha256: None,
            session_sha256: C.into(),
        }
    }

    #[test]
    fn mutation_terminal_requires_durable_evidence() {
        let terminal = Terminal {
            run_id: context().run_id,
            operation: "ios-shrink".into(),
            status: "needs-action".into(),
            target: request_target(&target()),
            plan_id: Some(PLAN_ID.into()),
            ticket_sha256: None,
            ssh_config_sha256: Some(C.into()),
            observed_identity: Some(
                json!({"environment": "ios", "source": "IODeviceTree:/chosen", "ecid": target().ecid}),
            ),
            intent_receipt_sha256: Some(C.into()),
            dispatch_intent_sha256: Some(A.into()),
            ledger_key: Some(A.into()),
            mutation_count: 1,
            dispatch_state: "reported".into(),
            needs_action: Some("collect-ticket".into()),
            result: Some(json!({"state": "submitted"})),
            message: None,
            receipt_sha256: C.into(),
        };
        let converted = terminal_binding(Operation::IosShrink, &terminal, identity()).unwrap();
        assert_eq!(converted.outcome, TerminalOutcome::Ok);
        assert_eq!(
            converted
                .mutation
                .unwrap()
                .terminal_receipt_sha256
                .as_deref(),
            Some(C)
        );

        let mut missing = terminal;
        missing.intent_receipt_sha256 = None;
        assert!(terminal_binding(Operation::IosShrink, &missing, identity()).is_err());
    }

    #[test]
    fn replayed_mutations_bind_the_saved_terminal_status() {
        let ios = Terminal {
            run_id: context().run_id,
            operation: "ios-shrink".into(),
            status: "needs-action".into(),
            target: request_target(&target()),
            plan_id: Some(PLAN_ID.into()),
            ticket_sha256: None,
            ssh_config_sha256: Some(C.into()),
            observed_identity: Some(
                json!({"environment": "ios", "source": "IODeviceTree:/chosen", "ecid": target().ecid}),
            ),
            intent_receipt_sha256: Some(C.into()),
            dispatch_intent_sha256: Some(A.into()),
            ledger_key: Some(A.into()),
            mutation_count: 1,
            dispatch_state: "replayed".into(),
            needs_action: Some("collect-ticket".into()),
            result: Some(json!({
                "ledger_receipt_sha256": C,
                "ledger_status": "needs-action",
                "ledger_result": {"state": "submitted"},
            })),
            message: None,
            receipt_sha256: A.into(),
        };
        let converted = terminal_binding(Operation::IosShrink, &ios, identity()).unwrap();
        assert_eq!(converted.outcome, TerminalOutcome::Ok);
        assert_eq!(
            converted
                .mutation
                .unwrap()
                .terminal_receipt_sha256
                .as_deref(),
            Some(C)
        );

        let mut linux = ios.clone();
        linux.operation = "linux-apply".into();
        linux.status = "ok".into();
        linux.needs_action = None;
        linux.result = Some(json!({
            "ledger_receipt_sha256": C,
            "ledger_status": "ok",
            "ledger_result": {"state": "updated"},
        }));
        assert_eq!(
            terminal_binding(Operation::LinuxApply, &linux, identity())
                .unwrap()
                .outcome,
            TerminalOutcome::Ok
        );

        let mut conflict = ios;
        conflict.result.as_mut().unwrap()["ledger_status"] = Value::String("failed".into());
        assert!(terminal_binding(Operation::IosShrink, &conflict, identity()).is_err());

        let mut missing_result = conflict;
        missing_result.result.as_mut().unwrap()["ledger_status"] =
            Value::String("needs-action".into());
        missing_result
            .result
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("ledger_result");
        assert!(terminal_binding(Operation::IosShrink, &missing_result, identity()).is_err());
    }

    struct Fixture {
        _temp: TempDir,
        records: PathBuf,
        ticket_path: PathBuf,
        terminal: Terminal,
        document: TicketDocument,
    }

    impl Fixture {
        fn valid() -> Self {
            let before = p105_before();
            let linux_uuid = deterministic_linux_uuid(PLAN_ID, &target().ecid).unwrap();
            let after = allocated_after(&before, &linux_uuid);
            let document = TicketDocument {
                kind: TICKET_KIND.into(),
                product: "iPad2,5".into(),
                build: "13G36".into(),
                before: BASE64.encode(before),
                after: BASE64.encode(after),
                volume_identity: BASE64.encode([0x55; 12]),
                filesystem_bytes: DATA_TARGET_BYTES,
                used_bytes: DATA_TARGET_BYTES,
                block_bytes: BLOCK_BYTES,
                requested_bytes: DATA_TARGET_BYTES,
                target_bytes: DATA_TARGET_BYTES,
                space: "linux".into(),
                replace_following: false,
            };
            Self::from_document(document)
        }

        fn from_document(document: TicketDocument) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let records = fs::canonicalize(temp.path()).unwrap().join("records");
            fs::create_dir(&records).unwrap();
            fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
            let raw = ticket_bytes(&document);
            let before =
                decode_exact::<{ lwvm::HEADER_BYTES }>(&document.before, "before").unwrap();
            let after = decode_exact::<{ lwvm::HEADER_BYTES }>(&document.after, "after").unwrap();
            let volume = decode_exact::<12>(&document.volume_identity, "volume").unwrap();
            let recovery = recovery_plan_id(
                &before,
                &after,
                &volume,
                document.filesystem_bytes,
                document.target_bytes,
            );
            let directory = records.join(&recovery);
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
            let ticket_path = directory.join(TICKET_NAME);
            fs::write(&ticket_path, &raw).unwrap();
            fs::set_permissions(&ticket_path, fs::Permissions::from_mode(0o400)).unwrap();
            let material = material_sha256(
                &document,
                &before,
                &after,
                &volume,
                PLAN_ID,
                &target(),
                LINUX_CELLS,
            )
            .unwrap();
            let result = json!({
                "kind": COLLECT_KIND,
                "schema": 1,
                "path": ticket_path.to_str().unwrap(),
                "ticketSHA256": hex_digest(&raw),
                "recoveryPlanID": recovery,
                "ticketKind": TICKET_KIND,
                "product": "iPad2,5",
                "build": "13G36",
                "resizePlanID": PLAN_ID,
                "identity": {
                    "schemaVersion": 1,
                    "scope": "device_identity",
                    "productType": "iPad2,5",
                    "buildVersion": "13G36",
                    "ecid": target().ecid,
                },
                "operation": completed_status(false),
                "acknowledgement": completed_status(true),
                "ticketPolicy": {"space": "linux", "replace_following": false},
                "materialSHA256": material,
                "source": "recovery-ticket-bound",
            });
            let terminal = Terminal {
                run_id: context().run_id,
                operation: "ios-collect-ticket".into(),
                status: "ok".into(),
                target: request_target(&target()),
                plan_id: Some(PLAN_ID.into()),
                ticket_sha256: None,
                ssh_config_sha256: Some(A.into()),
                observed_identity: Some(
                    json!({"environment": "ios", "source": "IODeviceTree:/chosen", "ecid": target().ecid}),
                ),
                intent_receipt_sha256: None,
                dispatch_intent_sha256: None,
                ledger_key: None,
                mutation_count: 0,
                dispatch_state: "not-started".into(),
                needs_action: None,
                result: Some(result),
                message: None,
                receipt_sha256: C.into(),
            };
            Self {
                _temp: temp,
                records,
                ticket_path,
                terminal,
                document,
            }
        }

        fn replace_raw(&mut self, raw: &[u8]) {
            fs::set_permissions(&self.ticket_path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&self.ticket_path, raw).unwrap();
            fs::set_permissions(&self.ticket_path, fs::Permissions::from_mode(0o400)).unwrap();
            self.terminal.result.as_mut().unwrap()["ticketSHA256"] = Value::String(hex_digest(raw));
        }

        fn check(&self) -> Result<CollectedTicket> {
            collected_ticket(&self.records, &self.terminal, PLAN_ID, &target())
        }
    }

    fn completed_status(acknowledged: bool) -> Value {
        json!({
            "schemaVersion": 1,
            "protocol": 2,
            "state": "mounted_resize_verified",
            "planID": PLAN_ID,
            "workerPID": 0,
            "beforeBytes": 60_701_716_480u64,
            "targetBytes": DATA_TARGET_BYTES,
            "observedBytes": DATA_TARGET_BYTES,
            "stepBytes": DATA_TARGET_BYTES,
            "recordTime": 1_796_000_000u64,
            "kernelErrno": 0,
            "canStop": false,
            "stopRequested": false,
            "acknowledged": acknowledged,
            "stepNumber": 2,
            "previousStepSeconds": 0,
            "stepDataBudgetBytes": 256u64 << 20,
        })
    }

    fn ticket_bytes(document: &TicketDocument) -> Vec<u8> {
        let mut bytes = canonical_bytes(&serde_json::to_value(document).unwrap()).unwrap();
        bytes.push(b'\n');
        bytes
    }

    fn install_plan_fixture(ticket: &CollectedTicket) -> (Layout, Vec<u8>) {
        let snapshot = lwvm::parse(
            &ticket.verified.allocated_header,
            &ticket.verified.allocated_header,
            Some(CAPACITY_BYTES),
        )
        .unwrap();
        let kernel: Vec<Value> = snapshot
            .partitions
            .iter()
            .map(|partition| {
                let extent = &partition.extents[0];
                json!({
                    "number": partition.number,
                    "start": extent.physical / 512,
                    "sectors": partition.bytes / 512,
                    "fs": null,
                    "fs_uuid": null,
                    "label": null,
                })
            })
            .collect();
        let inspect = json!({
            "disk": {
                "path": "/dev/applesftl0",
                "sector": BLOCK_BYTES,
                "bytes": CAPACITY_BYTES,
                "table": "lwvm",
                "table_sha256": hex_digest(&ticket.verified.allocated_header),
                "chunk_bytes": CHUNK_BYTES,
                "header": ticket.verified.allocated_header.iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>(),
            },
            "kernel": kernel,
        });
        let layout = Layout::from_inspect(&inspect).unwrap();
        let target = install_plan::choose(&layout).unwrap();
        let mut ids = [
            "33333333-3333-4333-8333-333333333333",
            "44444444-4444-4444-8444-444444444444",
            "22222222-2222-4222-8222-222222222222",
        ]
        .into_iter();
        let mut plan = install_plan::plan(
            &layout,
            &target,
            install_plan::Sizes {
                image_expanded: 1 << 30,
                layer_expanded: 1 << 20,
            },
            json!({"bytes": 1, "sha256": A}),
            json!({"path": "/run/orchard/layer", "sha256": C}),
            install_plan::entry("Omarchy A", None, "s5l8942x-p105"),
            None,
            None,
            &mut || ids.next().unwrap().into(),
        )
        .unwrap();
        plan["installed_evidence"] = Value::String("p105-autonomous-v1".into());
        (layout, serde_json::to_vec(&plan).unwrap())
    }

    fn p105_before() -> [u8; lwvm::HEADER_BYTES] {
        let mut header = [0u8; lwvm::HEADER_BYTES];
        header[..16].copy_from_slice(&lwvm::MAGIC);
        header[16..32].copy_from_slice(&[0x42; 16]);
        header[32..40].copy_from_slice(&CAPACITY_BYTES.to_le_bytes());
        header[40..44].copy_from_slice(&2u32.to_le_bytes());
        write_descriptor(
            &mut header,
            SYSTEM_DESCRIPTOR,
            &HFS_TYPE,
            &[0x11; 16],
            SYSTEM_BEGIN,
            SYSTEM_END,
            0,
            "System",
        );
        write_descriptor(
            &mut header,
            DATA_DESCRIPTOR,
            &HFS_TYPE,
            &[0x22; 16],
            SYSTEM_END,
            DATA_END,
            0x3000000000000,
            "Data",
        );
        let whole = CAPACITY_BYTES / CHUNK_BYTES;
        for slot in 0..1024u64 {
            let word = if slot == 0 {
                0xf000
            } else if slot >= whole {
                0xf3ff
            } else if slot <= 41 {
                (slot - 1) as u16
            } else if slot <= 946 {
                0x1000 | (slot - 42) as u16
            } else {
                0xf111
            };
            header[MAP + slot as usize * 2..MAP + slot as usize * 2 + 2]
                .copy_from_slice(&word.to_le_bytes());
        }
        let checksum = lwvm::checksum(&header);
        header[44..48].copy_from_slice(&checksum.to_le_bytes());
        header
    }

    #[allow(clippy::too_many_arguments)]
    fn write_descriptor(
        header: &mut [u8],
        at: usize,
        kind: &[u8; 16],
        identity: &[u8; 16],
        begin: u64,
        end: u64,
        attributes: u64,
        name: &str,
    ) {
        header[at..at + 16].copy_from_slice(kind);
        header[at + 16..at + 32].copy_from_slice(identity);
        header[at + 32..at + 40].copy_from_slice(&begin.to_le_bytes());
        header[at + 40..at + 48].copy_from_slice(&end.to_le_bytes());
        header[at + 48..at + 56].copy_from_slice(&attributes.to_le_bytes());
        header[at + 56..at + 128].copy_from_slice(&lwvm_name(name));
    }

    fn set_after(document: &mut TicketDocument, mutate: impl FnOnce(&mut [u8; 4096])) {
        let mut after = decode_exact::<4096>(&document.after, "after").unwrap();
        mutate(&mut after);
        after[44..48].fill(0);
        let checksum = lwvm::checksum(&after);
        after[44..48].copy_from_slice(&checksum.to_le_bytes());
        document.after = BASE64.encode(after);
    }

    fn released_after(before: &[u8; 4096]) -> [u8; 4096] {
        let mut after = *before;
        after[DATA_DESCRIPTOR + 40..DATA_DESCRIPTOR + 48]
            .copy_from_slice(&LINUX_BEGIN.to_le_bytes());
        for slot in 682..947usize {
            after[MAP + slot * 2..MAP + slot * 2 + 2].copy_from_slice(&0xf111u16.to_le_bytes());
        }
        after[44..48].fill(0);
        let checksum = lwvm::checksum(&after);
        after[44..48].copy_from_slice(&checksum.to_le_bytes());
        after
    }

    #[test]
    fn allocated_ticket_is_bound_to_exact_geometry_and_material() {
        let fixture = Fixture::valid();
        let ticket = fixture.check().unwrap();
        assert_eq!(ticket.binding.layout_class, "p105-allocated");
        assert_eq!(ticket.binding.linux_bytes, LINUX_BYTES);
        assert_eq!(ticket.binding.mapped_chunks, LINUX_CELLS);
        assert_eq!(
            ticket.binding.layout_sha256,
            ticket.verified.material_sha256
        );
        assert_eq!(ticket.verified.linux.virtual_begin, 45_665_857_536);
        assert_eq!(ticket.verified.linux.virtual_end, 63_417_901_056);
        assert_eq!(ticket.verified.linux.physical_begin, 45_768_245_248);
        assert_eq!(ticket.verified.linux.bytes, 17_752_043_520);
    }

    #[test]
    fn protected_ticket_reopens_from_the_exact_durable_binding() {
        let fixture = Fixture::valid();
        let collected = fixture.check().unwrap();
        let plan = PlanBinding {
            plan_id: PLAN_ID.into(),
            receipt_sha256: C.into(),
        };

        let reopened = reopen_ticket(&fixture.records, &collected.binding, &plan, &target())
            .expect("reopen protected ticket");
        assert_eq!(reopened, collected.verified);
    }

    #[test]
    fn protected_ticket_reopen_rejects_binding_plan_and_file_drift() {
        let mut fixture = Fixture::valid();
        let collected = fixture.check().unwrap();
        let plan = PlanBinding {
            plan_id: PLAN_ID.into(),
            receipt_sha256: C.into(),
        };

        let mut changed = collected.binding.clone();
        changed.mapped_chunks -= 1;
        assert!(reopen_ticket(&fixture.records, &changed, &plan, &target()).is_err());

        let other_plan = PlanBinding {
            plan_id: A.into(),
            receipt_sha256: C.into(),
        };
        assert!(
            reopen_ticket(&fixture.records, &collected.binding, &other_plan, &target()).is_err()
        );

        let mut document = fixture.document.clone();
        document.space = "released".into();
        fixture.replace_raw(&ticket_bytes(&document));
        assert!(reopen_ticket(&fixture.records, &collected.binding, &plan, &target()).is_err());
    }

    #[test]
    fn protected_ticket_reopen_rejects_unsafe_ticket_metadata() {
        let fixture = Fixture::valid();
        let collected = fixture.check().unwrap();
        let plan = PlanBinding {
            plan_id: PLAN_ID.into(),
            receipt_sha256: C.into(),
        };
        fs::set_permissions(&fixture.ticket_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(reopen_ticket(&fixture.records, &collected.binding, &plan, &target()).is_err());
    }

    #[test]
    fn final_r14_fixture_and_physical_ticket_bytes_match_the_install_split() {
        let source_before = r14_source_header(FINAL_R14_BEFORE_LWVM);
        let source_allocated = r14_source_header(FINAL_R14_ALLOCATED_LWVM);
        assert_eq!(
            hex_digest(&source_before),
            "9ecee816208974a09d0620e91f739c93d3e9ab5b174d5084d8b60851dc1ed4de"
        );
        assert_eq!(
            hex_digest(&source_allocated),
            "790889eaf0b271c514c998a438abb633b822a9d9bb83024caa16b01f7d517915"
        );
        assert_eq!(
            hex_digest(FINAL_R14_TICKET),
            "67f122d7ec13865fad2a0617e181545c0d0e5a8c991dbade6f958dbf2fe7196a"
        );
        let document = parse_ticket(FINAL_R14_TICKET).unwrap();
        validate_ticket_document(&document, &target()).unwrap();
        let before = decode_exact::<{ lwvm::HEADER_BYTES }>(&document.before, "before").unwrap();
        let after = decode_exact::<{ lwvm::HEADER_BYTES }>(&document.after, "after").unwrap();
        assert_eq!(
            hex_digest(&before),
            "861512d636c6fdb784a39063fd5b4b23b7d9fe43fef7176d3a9bbf5a9cf18412"
        );
        assert_eq!(
            hex_digest(&after),
            "4688c7e2ca6584b733a379e80b456eda135a8eeae2ccd921fa4973b546671afc"
        );

        let derived = deterministic_linux_uuid(PLAN_ID, &target().ecid).unwrap();
        assert_eq!(hex(&derived), "7909194a359044b8ac47afa24f30eee7");
        // The captured R1.4 ticket carries the Linux identity of the unit it
        // was recorded on, not of the fixture target's made-up ECID.
        let linux_uuid: [u8; 16] = [
            0x80, 0x84, 0x27, 0xd3, 0xfd, 0x9d, 0x4c, 0xff, 0xba, 0x2b, 0x96, 0x70, 0x0a, 0x18, 0xa6, 0x1d,
        ];
        assert_eq!(
            r14_physical_header(source_before, None),
            before,
            "the ticket preimage must be the final R1.4 fixture with its production disk prefix"
        );
        assert_eq!(
            r14_physical_header(source_allocated, Some(&linux_uuid)),
            after,
            "the allocated ticket must be the final R1.4 fixture with its run-bound Linux identity"
        );

        let linux = verify_allocated_headers(&before, &after, &linux_uuid).unwrap();
        assert_eq!(linux.bytes, 17_752_043_520);

        let split = lwvm::split_linux_tail(
            &after,
            &after,
            linux.number,
            "11111111-2222-4333-8444-555555555555",
            512 << 20,
            8 << 30,
        )
        .unwrap();
        assert_eq!(
            hex_digest(&after),
            "4688c7e2ca6584b733a379e80b456eda135a8eeae2ccd921fa4973b546671afc",
            "the exact allocated header is the p3-to-p4 split preimage"
        );
        let planned = lwvm::parse(&split.header, &split.header, Some(CAPACITY_BYTES)).unwrap();
        assert_eq!(planned.partitions.len(), 4);
        let geometry: Vec<(usize, u64, u64, u64, u64)> = planned
            .partitions
            .iter()
            .map(|part| {
                let [extent] = part.extents.as_slice() else {
                    panic!("the qualified P105 partition is not physically contiguous")
                };
                (
                    part.number,
                    part.begin,
                    part.bytes,
                    extent.physical,
                    extent.bytes,
                )
            })
            .collect();
        assert_eq!(
            geometry,
            vec![
                (1, 24_576, 2_716_160_000, 67_108_864, 2_716_160_000),
                (
                    2,
                    2_716_184_576,
                    42_949_672_960,
                    2_818_572_288,
                    42_949_672_960,
                ),
                (
                    3,
                    45_665_857_536,
                    17_215_172_608,
                    45_768_245_248,
                    17_215_172_608,
                ),
                (4, 62_881_030_144, 536_870_912, 63_015_223_296, 536_870_912,),
            ]
        );
    }

    fn r14_source_header(encoded: &[u8]) -> [u8; lwvm::HEADER_BYTES] {
        let encoded = std::str::from_utf8(encoded).unwrap().trim();
        decode_exact(encoded, "R1.4 source fixture").unwrap()
    }

    fn r14_physical_header(
        mut header: [u8; lwvm::HEADER_BYTES],
        linux_uuid: Option<&[u8; 16]>,
    ) -> [u8; lwvm::HEADER_BYTES] {
        let count = le32(&header, 40) as usize;
        for index in 0..count {
            let descriptor = SYSTEM_DESCRIPTOR + index * 128;
            let begin = le64(&header, descriptor + 32) + 20_480;
            let end = le64(&header, descriptor + 40) + 20_480;
            header[descriptor + 32..descriptor + 40].copy_from_slice(&begin.to_le_bytes());
            header[descriptor + 40..descriptor + 48].copy_from_slice(&end.to_le_bytes());
        }
        if let Some(linux_uuid) = linux_uuid {
            header[LINUX_DESCRIPTOR + 16..LINUX_DESCRIPTOR + 32].copy_from_slice(linux_uuid);
        }
        header[44..48].fill(0);
        let checksum = lwvm::checksum(&header);
        header[44..48].copy_from_slice(&checksum.to_le_bytes());
        header
    }

    #[test]
    fn p105_install_layout_binds_the_exact_root_tail_split() {
        let fixture = Fixture::valid();
        let ticket = fixture.check().unwrap();
        let (layout, payload) = install_plan_fixture(&ticket);
        let admitted = admit_p105_install_layout(&ticket, &target(), &layout, &payload).unwrap();
        assert_eq!(admitted.plan_sha256, hex_digest(&payload));
        assert_eq!(admitted.table.inspected_entries, 3);
        assert_eq!(admitted.table.planned_entries, 4);
        assert_eq!(admitted.root.number, 3);
        assert_eq!(admitted.root.bytes, 17_215_172_608);
        assert_eq!(admitted.root.virtual_begin, 45_665_857_536);
        assert_eq!(admitted.root.virtual_end, 62_881_030_144);
        assert_eq!(admitted.boot.number, 4);
        assert_eq!(admitted.boot.bytes, 536_870_912);
        assert_eq!(admitted.boot.physical_begin, 63_015_223_296);
        assert_eq!(admitted.boot.virtual_end, 63_417_901_056);
    }

    #[test]
    fn p105_install_layout_rejects_policy_geometry_and_ticket_swaps() {
        let fixture = Fixture::valid();
        let ticket = fixture.check().unwrap();
        let (layout, payload) = install_plan_fixture(&ticket);

        let mut plan: Value = serde_json::from_slice(&payload).unwrap();
        plan.as_object_mut().unwrap().remove("installed_evidence");
        assert!(admit_p105_install_layout(
            &ticket,
            &target(),
            &layout,
            &serde_json::to_vec(&plan).unwrap()
        )
        .is_err());

        let mut plan: Value = serde_json::from_slice(&payload).unwrap();
        plan["root"]["blocks"] = json!(plan["root"]["blocks"].as_u64().unwrap() - 1);
        assert!(admit_p105_install_layout(
            &ticket,
            &target(),
            &layout,
            &serde_json::to_vec(&plan).unwrap()
        )
        .is_err());

        let mut changed_layout = layout.clone();
        changed_layout.disk.table_sha256 = A.into();
        assert!(admit_p105_install_layout(&ticket, &target(), &changed_layout, &payload).is_err());

        let mut changed_ticket = ticket.clone();
        changed_ticket.binding.linux_partuuid = "55555555-5555-4555-8555-555555555555".into();
        assert!(admit_p105_install_layout(&changed_ticket, &target(), &layout, &payload).is_err());
    }

    #[test]
    fn completed_multi_step_status_is_typed_strictly() {
        let fixture = Fixture::valid();
        fixture.check().unwrap();

        let mut no_step = Fixture::valid();
        for name in ["operation", "acknowledgement"] {
            let status = no_step.terminal.result.as_mut().unwrap()[name]
                .as_object_mut()
                .unwrap();
            for field in ["stepNumber", "previousStepSeconds", "stepDataBudgetBytes"] {
                status.remove(field);
            }
        }
        no_step.check().unwrap();

        let mut incomplete_step = Fixture::valid();
        incomplete_step.terminal.result.as_mut().unwrap()["operation"]
            .as_object_mut()
            .unwrap()
            .remove("stepNumber");
        assert!(incomplete_step.check().is_err());

        let mut bad_previous = Fixture::valid();
        bad_previous.terminal.result.as_mut().unwrap()["operation"]["previousStepSeconds"] =
            Value::Null;
        assert!(bad_previous.check().is_err());

        let mut bad_budget = Fixture::valid();
        bad_budget.terminal.result.as_mut().unwrap()["acknowledgement"]["stepDataBudgetBytes"] =
            json!((256u64 << 20) + 1);
        assert!(bad_budget.check().is_err());
    }

    #[test]
    fn free_tail_and_264_cells_are_rejected() {
        let mut document = Fixture::valid().document;
        document.space = "free".into();
        assert!(Fixture::from_document(document).check().is_err());

        let mut released = Fixture::valid().document;
        let before = decode_exact::<4096>(&released.before, "before").unwrap();
        released.after = BASE64.encode(released_after(&before));
        assert!(Fixture::from_document(released).check().is_err());

        let mut document = Fixture::valid().document;
        set_after(&mut document, |after| {
            after[MAP + 946 * 2..MAP + 946 * 2 + 2].copy_from_slice(&0xf111u16.to_le_bytes());
        });
        assert!(Fixture::from_document(document).check().is_err());
    }

    #[test]
    fn changed_header_and_wrong_linux_uuid_are_rejected() {
        let mut document = Fixture::valid().document;
        set_after(&mut document, |after| after[0x600] ^= 1);
        assert!(Fixture::from_document(document).check().is_err());

        let mut document = Fixture::valid().document;
        set_after(&mut document, |after| after[LINUX_DESCRIPTOR + 16] ^= 1);
        assert!(Fixture::from_document(document).check().is_err());
    }

    #[test]
    fn terminal_path_and_hash_are_bound_to_the_file() {
        let mut wrong_path = Fixture::valid();
        wrong_path.terminal.result.as_mut().unwrap()["path"] = Value::String(
            wrong_path
                .records
                .join("outside.json")
                .display()
                .to_string(),
        );
        assert!(wrong_path.check().is_err());

        let mut wrong_hash = Fixture::valid();
        wrong_hash.terminal.result.as_mut().unwrap()["ticketSHA256"] = Value::String(A.into());
        assert!(wrong_hash.check().is_err());
    }

    #[test]
    fn symlink_and_mutable_ticket_modes_are_rejected() {
        let symlinked = Fixture::valid();
        let other = symlinked.records.join("other-ticket");
        fs::copy(&symlinked.ticket_path, &other).unwrap();
        fs::remove_file(&symlinked.ticket_path).unwrap();
        symlink(&other, &symlinked.ticket_path).unwrap();
        assert!(symlinked.check().is_err());

        let mutable = Fixture::valid();
        fs::set_permissions(&mutable.ticket_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(mutable.check().is_err());

        let linked = Fixture::valid();
        fs::hard_link(&linked.ticket_path, linked.records.join("ticket-copy")).unwrap();
        assert!(linked.check().is_err());
    }

    #[test]
    fn directory_traversal_rejects_symlinks_and_uses_held_descriptors() {
        let mut ancestor = Fixture::valid();
        let alias = ancestor.records.parent().unwrap().join("records-alias");
        symlink(&ancestor.records, &alias).unwrap();
        let recovery = ancestor
            .ticket_path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        ancestor.terminal.result.as_mut().unwrap()["path"] = Value::String(
            alias
                .join(&recovery)
                .join(TICKET_NAME)
                .display()
                .to_string(),
        );
        assert!(collected_ticket(&alias, &ancestor.terminal, PLAN_ID, &target()).is_err());

        let plan_link = Fixture::valid();
        let recovery = plan_link.ticket_path.parent().unwrap().to_path_buf();
        let saved = plan_link.records.join("saved-plan");
        fs::rename(&recovery, &saved).unwrap();
        symlink(&saved, &recovery).unwrap();
        assert!(plan_link.check().is_err());

        let records_swap = Fixture::valid();
        let records_descriptor =
            open_absolute_directory(&records_swap.records, "records directory").unwrap();
        require_private_directory(&records_descriptor, "records directory").unwrap();
        let recovery_name = records_swap
            .ticket_path
            .parent()
            .unwrap()
            .file_name()
            .unwrap();
        let saved_records = records_swap.records.with_extension("held");
        fs::rename(&records_swap.records, &saved_records).unwrap();
        fs::create_dir(&records_swap.records).unwrap();
        fs::set_permissions(&records_swap.records, fs::Permissions::from_mode(0o700)).unwrap();
        let held_plan = open_directory_at(
            &records_descriptor,
            recovery_name,
            "recovery-plan directory",
        )
        .unwrap();
        require_private_directory(&held_plan, "recovery-plan directory").unwrap();
        assert_eq!(
            read_private_ticket_at(&held_plan).unwrap(),
            ticket_bytes(&records_swap.document)
        );

        let plan_swap = Fixture::valid();
        let records_descriptor =
            open_absolute_directory(&plan_swap.records, "records directory").unwrap();
        let recovery_name = plan_swap.ticket_path.parent().unwrap().file_name().unwrap();
        let plan_descriptor = open_directory_at(
            &records_descriptor,
            recovery_name,
            "recovery-plan directory",
        )
        .unwrap();
        let original_plan = plan_swap.ticket_path.parent().unwrap();
        let saved_plan = plan_swap.records.join("held-plan");
        fs::rename(original_plan, &saved_plan).unwrap();
        fs::create_dir(original_plan).unwrap();
        fs::set_permissions(original_plan, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            read_private_ticket_at(&plan_descriptor).unwrap(),
            ticket_bytes(&plan_swap.document)
        );
    }

    #[test]
    fn extra_duplicate_and_noncanonical_json_are_rejected() {
        let mut extra = Fixture::valid();
        let mut value = serde_json::to_value(&extra.document).unwrap();
        value["extra"] = Value::Bool(true);
        let mut raw = canonical_bytes(&value).unwrap();
        raw.push(b'\n');
        extra.replace_raw(&raw);
        assert!(extra.check().is_err());

        let mut duplicate = Fixture::valid();
        let mut raw = ticket_bytes(&duplicate.document);
        raw.truncate(raw.len() - 2);
        raw.extend_from_slice(b",\"space\":\"linux\"}\n");
        duplicate.replace_raw(&raw);
        assert!(duplicate.check().is_err());

        let mut spaced = Fixture::valid();
        let raw = serde_json::to_vec_pretty(&spaced.document).unwrap();
        spaced.replace_raw(&raw);
        assert!(spaced.check().is_err());
    }
}
