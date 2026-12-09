//! Durable host journal for the clean external-resize and install sequence.
//!
//! The journal is the coordinator's authority for resuming a run. It binds
//! every phase to one physical target and one verified driver release. The
//! two storage mutations publish their dispatch intent before the driver is
//! called. If Orchard restarts while either call is outstanding, the journal
//! requires a fresh, authenticated driver status receipt before work can
//! continue.

use super::protocol::{MutationState, MutationStatus, UpdateProvider};
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const KIND: &str = "orchard.external-resize-journal.v1";
const SCHEMA: u32 = 1;
const JOURNAL: &str = "journal.json";
const LOCK: &str = "journal.lock";
const MAX_BYTES: u64 = 128 << 10;
const MAX_ATTEMPTS: usize = 16;
const IOS_SHRINK_BYTES: u64 = 40 << 30;
const P105_SECTOR_BYTES: u64 = 4096;
const P105_MEDIA_BYTES: u64 = 64_000_000_000;
const P105_CHUNK_BYTES: u64 = 64 << 20;
const P105_LINUX_VIRTUAL_BEGIN: u64 = 45_665_857_536;
const P105_LINUX_VIRTUAL_END: u64 = 63_417_901_056;
const P105_LINUX_PHYSICAL_BEGIN: u64 = 45_768_245_248;
const P105_LINUX_BYTES: u64 = 17_752_043_520;
const P105_ROOT_BYTES: u64 = P105_LINUX_BYTES - P105_BOOT_BYTES;
const P105_BOOT_BYTES: u64 = 512 << 20;
const LINUX_DATA_TYPE: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
const XBOOTLDR_TYPE: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JournalDirectoryState {
    Empty,
    LockOnly,
    Published,
}

/// The complete clean-resize sequence. Installed launch starts only after
/// this journal reaches [`RunOutcome::Completed`].
pub const OPERATIONS: [Operation; 9] = [
    Operation::IosPrepare,
    Operation::IosPlan,
    Operation::IosShrink,
    Operation::IosCollectTicket,
    Operation::NativeProve,
    Operation::LinuxPreflight,
    Operation::LinuxApply,
    Operation::IosVerify,
    Operation::OrchardInstall,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    IosPrepare,
    IosPlan,
    IosShrink,
    IosCollectTicket,
    NativeProve,
    LinuxPreflight,
    LinuxApply,
    IosVerify,
    OrchardInstall,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IosPrepare => "ios-prepare",
            Self::IosPlan => "ios-plan",
            Self::IosShrink => "ios-shrink",
            Self::IosCollectTicket => "ios-collect-ticket",
            Self::NativeProve => "native-prove",
            Self::LinuxPreflight => "linux-preflight",
            Self::LinuxApply => "linux-apply",
            Self::IosVerify => "ios-verify",
            Self::OrchardInstall => "orchard-install",
        }
    }

    fn mutation(self) -> bool {
        matches!(self, Self::IosShrink | Self::LinuxApply)
    }

    fn requires_plan(self) -> bool {
        !matches!(self, Self::IosPrepare | Self::IosPlan)
    }

    fn requires_ticket(self) -> bool {
        matches!(
            self,
            Self::NativeProve
                | Self::LinuxPreflight
                | Self::LinuxApply
                | Self::IosVerify
                | Self::OrchardInstall
        )
    }

    fn requires_boot_identity(self) -> bool {
        matches!(
            self,
            Self::NativeProve | Self::LinuxPreflight | Self::LinuxApply | Self::OrchardInstall
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetBinding {
    pub board: String,
    pub hardware_model: String,
    pub product: String,
    pub ios_build: String,
    pub ecid: String,
    pub capacity_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseBinding {
    pub index_sha256: String,
    pub archive_sha256: String,
    pub manifest_sha256: String,
    pub source_revision: String,
    pub driver_revision: String,
    pub orchard_recovery_revision: String,
    pub storage_fence_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentReceipt {
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberReceipt {
    pub path: String,
    pub bytes: u64,
    pub mode: u32,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderBinding {
    pub repository: String,
    pub revision: String,
    pub index: ContentReceipt,
    pub archive: ContentReceipt,
    pub manifest_sha256: String,
    pub materializer: MemberReceipt,
    pub recipe: MemberReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePublicKeyBinding {
    pub algorithm: String,
    pub bytes: u64,
    pub sha256: String,
    pub blob_sha256: String,
    pub comment: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMaterializationBinding {
    pub request: MemberReceipt,
    pub manifest: MemberReceipt,
    pub client_public: NativePublicKeyBinding,
    pub host_public: NativePublicKeyBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeInputsBinding {
    pub ios_kloader: MemberReceipt,
    pub ibss_raw: MemberReceipt,
    pub ibec_raw: MemberReceipt,
    pub ramdisk: MemberReceipt,
    pub devicetree_img3: MemberReceipt,
    pub kernelcache_img3: MemberReceipt,
    pub recovery_marker: MemberReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRouteBinding {
    pub name: String,
    pub provider: ProviderBinding,
    pub launch_contract_sha256: String,
    pub materialization: NativeMaterializationBinding,
    pub launcher: MemberReceipt,
    pub host_key: MemberReceipt,
    pub inputs: NativeInputsBinding,
    pub boot_payload_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinuxRouteBinding {
    pub name: String,
    pub orchard_repository: String,
    pub orchard_revision: String,
    pub index: ContentReceipt,
    pub release: ContentReceipt,
    pub platform_layer: ContentReceipt,
    pub install_tools: ContentReceipt,
    pub m1n1: ContentReceipt,
    pub m1n1_revision: String,
    pub m1n1_source_key: String,
    pub devicetree: MemberReceipt,
    pub storage_fence: MemberReceipt,
    pub authorized_keys: MemberReceipt,
    pub authorized_key_blob_sha256: String,
    pub boot_payload_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteBinding {
    pub native: NativeRouteBinding,
    pub linux: LinuxRouteBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum BoardDataSourceBinding {
    Explicit { inventory_sha256: String },
    Archive { bytes: u64, sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardDataBinding {
    pub inventory_sha256: String,
    pub file_count: u64,
    pub total_bytes: u64,
    pub source: BoardDataSourceBinding,
}

impl From<&crate::board_data_snapshot::Receipt> for BoardDataBinding {
    fn from(receipt: &crate::board_data_snapshot::Receipt) -> BoardDataBinding {
        let source = match &receipt.source {
            crate::board_data_snapshot::SourceReceipt::Explicit { inventory_sha256 } => {
                BoardDataSourceBinding::Explicit {
                    inventory_sha256: inventory_sha256.clone(),
                }
            }
            crate::board_data_snapshot::SourceReceipt::Archive { bytes, sha256 } => {
                BoardDataSourceBinding::Archive {
                    bytes: *bytes,
                    sha256: sha256.clone(),
                }
            }
        };
        BoardDataBinding {
            inventory_sha256: receipt.inventory_sha256.clone(),
            file_count: receipt.file_count,
            total_bytes: receipt.total_bytes,
            source,
        }
    }
}

#[cfg(test)]
pub(crate) fn test_board_data_binding() -> BoardDataBinding {
    BoardDataBinding {
        inventory_sha256: "9".repeat(64),
        file_count: 12,
        total_bytes: 4096,
        source: BoardDataSourceBinding::Explicit {
            inventory_sha256: "9".repeat(64),
        },
    }
}

#[cfg(test)]
pub(crate) fn test_run_binding(board_data: BoardDataBinding) -> RunBinding {
    let mut binding = tests::binding();
    binding.board_data = board_data;
    binding
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunBinding {
    pub run_id: String,
    pub target: TargetBinding,
    pub board_data: BoardDataBinding,
    pub release: ReleaseBinding,
    pub routes: RouteBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanBinding {
    /// The HFS resize plan ID used by ios-plan and ios-shrink.
    pub plan_id: String,
    pub receipt_sha256: String,
}

/// The only recovery ticket shape accepted by the P105 install route. The
/// names mirror the resize-hfs result: the requested space is assigned to a
/// Linux partition rather than released as unowned LwVM chunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketBinding {
    pub ticket_sha256: String,
    pub layout_sha256: String,
    pub resize_plan_id: String,
    pub recovery_plan_id: String,
    pub before_header_sha256: String,
    pub allocated_header_sha256: String,
    pub volume_identity_sha256: String,
    pub layout_class: String,
    pub space: String,
    pub created_linux: bool,
    pub replace_following: bool,
    pub linux_number: u32,
    pub linux_partuuid: String,
    pub linux_virtual_begin: u64,
    pub linux_virtual_end: u64,
    pub linux_physical_begin: u64,
    pub chunk_bytes: u64,
    pub linux_bytes: u64,
    pub mapped_chunks: u32,
}

/// The live LwVM table which the guarded install inspected and the exact
/// count-four table which its Plan payload asks the recovery receiver to
/// publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallTableBinding {
    pub path: String,
    pub kind: String,
    pub sector_bytes: u64,
    pub media_bytes: u64,
    pub chunk_bytes: u64,
    pub inspected_header_sha256: String,
    pub planned_header_sha256: String,
    pub inspected_entries: u32,
    pub planned_entries: u32,
}

/// One partition in the exact P105 root-tail split. Both its LwVM virtual
/// range and the contiguous physical range exposed by the kernel are bound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallPartitionBinding {
    pub number: u32,
    pub name: String,
    pub kind: String,
    pub partuuid: String,
    pub virtual_begin: u64,
    pub virtual_end: u64,
    pub physical_begin: u64,
    pub bytes: u64,
    pub start_blocks: u64,
    pub blocks: u64,
    pub attributes: u64,
    pub create: bool,
    pub filesystem: String,
    pub filesystem_uuid: String,
    pub label: String,
}

/// Durable admission for the P105 Orchard install. It binds the exact raw
/// Plan payload, its source recovery ticket, and the resulting p3/p4 split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallLayoutBinding {
    pub installed_evidence: String,
    pub plan_sha256: String,
    pub entry_id: String,
    pub image_sha256: String,
    pub layer_sha256: String,
    pub hfs_plan_id: String,
    pub recovery_plan_id: String,
    pub ticket_sha256: String,
    pub ticket_layout_sha256: String,
    pub before_header_sha256: String,
    pub allocated_header_sha256: String,
    pub volume_identity_sha256: String,
    pub root_split: bool,
    pub table: InstallTableBinding,
    pub root: InstallPartitionBinding,
    pub boot: InstallPartitionBinding,
}

impl InstallLayoutBinding {
    pub(crate) fn owns_entry(&self, entry: &str) -> bool {
        let root_token = self.root.partuuid.split('-').next().unwrap_or("");
        let prefix = format!("{}-{root_token}-", self.entry_id);
        entry.len() <= 256 && entry.strip_prefix(&prefix).is_some_and(|version|
            !version.is_empty() && version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalBinding {
    pub request_sha256: String,
    pub receipt_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityBinding {
    pub boot_sha256: Option<String>,
    pub session_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchBinding {
    pub request_sha256: String,
    pub intent_sha256: Option<String>,
    pub ledger_key: Option<String>,
    pub identity: IdentityBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverMutationEvidence {
    pub mutation_count: u32,
    pub ledger_key: String,
    pub intent_receipt_sha256: Option<String>,
    pub terminal_receipt_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalOutcome {
    Ok,
    NeedsAction,
    Failed,
    BlockedInspection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalBinding {
    pub receipt_sha256: String,
    pub outcome: TerminalOutcome,
    pub identity: IdentityBinding,
    pub mutation: Option<DriverMutationEvidence>,
    /// The versioned BLS file stem reported by the install receiver's Done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_entry: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryInspectionBinding {
    pub receipt_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PhaseState {
    Pending,
    Approved,
    Running,
    Dispatching,
    NeedsAction,
    Completed,
    InspectionRequired,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunOutcome {
    Active,
    Completed,
    InspectionRequired,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusBinding {
    pub dispatch_intent_sha256: String,
    pub plan_id: String,
    pub status_request_sha256: String,
    pub status_terminal_receipt_sha256: String,
    pub mutation_count: u32,
    pub state: RecordedMutationState,
    pub observation_sha256: String,
    pub intent_receipt_sha256: Option<String>,
    pub terminal_receipt_sha256: Option<String>,
    pub local_intent_sha256: Option<String>,
    pub ledger_key: String,
    pub orchard_recovery_revision: Option<String>,
    pub storage_fence_sha256: Option<String>,
    pub update_request_sha256: Option<String>,
    pub update_capabilities_sha256: Option<String>,
    pub update_provider: Option<UpdateProvider>,
    pub receipt_sha256: String,
}

/// Binds a status response to the unresolved attempt and to the validated
/// outer status invocation. Each mutation attempt has a unique intent hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusResolutionBinding {
    pub status_request_sha256: String,
    pub status_terminal_receipt_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordedMutationState {
    NotStarted,
    Completed,
    InspectionRequired,
}

impl From<MutationState> for RecordedMutationState {
    fn from(state: MutationState) -> Self {
        match state {
            MutationState::NotStarted => Self::NotStarted,
            MutationState::Completed => Self::Completed,
            MutationState::InspectionRequired => Self::InspectionRequired,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub approval: Option<ApprovalBinding>,
    pub dispatch: DispatchBinding,
    pub terminal: Option<TerminalBinding>,
    pub status: Option<StatusBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub operation: Operation,
    pub state: PhaseState,
    pub approval: Option<ApprovalBinding>,
    pub attempts: Vec<Attempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_inspection: Option<EntryInspectionBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    pub binding: RunBinding,
    pub plan: Option<PlanBinding>,
    pub ticket: Option<TicketBinding>,
    #[serde(default)]
    pub install_layout: Option<InstallLayoutBinding>,
    pub phases: Vec<Phase>,
    pub outcome: RunOutcome,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    kind: String,
    schema: u32,
    journal: Journal,
    receipt_sha256: String,
}

/// Holds the per-run journal lock and persists each accepted transition.
#[derive(Debug)]
pub struct Store {
    directory: PathBuf,
    _lock: File,
    journal: Journal,
    poisoned: bool,
    #[cfg(test)]
    persist_failure: Option<PersistStage>,
}

/// A capability issued only by a journal which durably completed every
/// resize and install phase. Run discovery uses it to retain the same run for
/// installed-system qualification without trusting a caller-supplied state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedRunReceipt {
    pub(crate) run_id: String,
    pub(crate) target: TargetBinding,
    pub(crate) journal_directory: PathBuf,
}

#[cfg(test)]
impl CompletedRunReceipt {
    pub(crate) fn for_test(
        run_id: String,
        target: TargetBinding,
        journal_directory: PathBuf,
    ) -> Self {
        Self {
            run_id,
            target,
            journal_directory,
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistStage {
    TempFsync,
    Rename,
    DirectoryFsync,
    Readback,
}

impl Store {
    /// Creates one private run directory and its initial durable journal.
    pub fn create(directory: &Path, binding: RunBinding) -> Result<Self> {
        validate_binding(&binding)?;
        let parent = directory
            .parent()
            .ok_or_else(|| format_error("the resize journal has no parent"))?;
        if fs::symlink_metadata(directory).is_ok() {
            return Err(Error::new(
                Code::Refused,
                "the resize journal directory already exists",
            ));
        }
        create_private_directory(directory)?;
        set_mode(directory, 0o700)?;
        sync_dir(directory)?;
        sync_dir(parent)?;
        validate_directory(directory)?;
        let lock = open_lock(directory, true)?;
        Self::initialize_locked(directory, binding, lock)
    }

    /// Opens a published journal or completes its one safe initialization
    /// prefix. A crash may leave only the private directory, or that
    /// directory plus its zero-length lock. Every other unpublished shape is
    /// retained for inspection.
    pub fn open_or_initialize(directory: &Path, binding: RunBinding) -> Result<Self> {
        validate_binding(&binding)?;
        validate_directory(directory)?;
        match journal_directory_state(directory)? {
            JournalDirectoryState::Published => Self::open(directory, &binding),
            JournalDirectoryState::Empty | JournalDirectoryState::LockOnly => {
                let lock = open_or_create_lock(directory)?;
                match journal_directory_state(directory)? {
                    JournalDirectoryState::LockOnly => {
                        Self::initialize_locked(directory, binding, lock)
                    }
                    JournalDirectoryState::Published => {
                        Self::open_locked(directory, &binding, lock)
                    }
                    JournalDirectoryState::Empty => Err(format_error(
                        "the resize journal lock disappeared during initialization",
                    )),
                }
            }
        }
    }

    fn initialize_locked(directory: &Path, binding: RunBinding, lock: File) -> Result<Self> {
        let journal = Journal {
            binding,
            plan: None,
            ticket: None,
            install_layout: None,
            phases: OPERATIONS
                .iter()
                .copied()
                .map(|operation| Phase {
                    operation,
                    state: PhaseState::Pending,
                    approval: None,
                    attempts: Vec::new(),
                    entry_inspection: None,
                })
                .collect(),
            outcome: RunOutcome::Active,
        };
        let mut store = Self {
            directory: directory.to_owned(),
            _lock: lock,
            journal,
            poisoned: false,
            #[cfg(test)]
            persist_failure: None,
        };
        store.persist()?;
        Ok(store)
    }

    /// Opens an existing journal only when its immutable run binding matches.
    /// An interrupted mutation becomes inspection-required before this call
    /// returns. An interrupted read-only operation returns to pending while
    /// retaining its incomplete attempt as evidence.
    pub fn open(directory: &Path, expected: &RunBinding) -> Result<Self> {
        validate_binding(expected)?;
        validate_directory(directory)?;
        let lock = open_lock(directory, false)?;
        Self::open_locked(directory, expected, lock)
    }

    fn open_locked(directory: &Path, expected: &RunBinding, lock: File) -> Result<Self> {
        let bytes = read_bounded(&directory.join(JOURNAL))?;
        let mut journal = decode(&bytes)?;
        if &journal.binding != expected {
            return Err(Error::new(
                Code::DeviceChanged,
                "the resize journal belongs to another target or release",
            ));
        }
        validate_journal(&journal)?;
        let mut changed = false;
        if journal.outcome == RunOutcome::Active {
            if let Some(phase) = journal
                .phases
                .iter_mut()
                .find(|phase| matches!(phase.state, PhaseState::Running | PhaseState::Dispatching))
            {
                if phase.operation.mutation() || phase.state == PhaseState::Dispatching {
                    phase.state = PhaseState::InspectionRequired;
                    journal.outcome = RunOutcome::InspectionRequired;
                } else {
                    phase.state = PhaseState::Pending;
                }
                changed = true;
            }
        }
        let mut store = Self {
            directory: directory.to_owned(),
            _lock: lock,
            journal,
            poisoned: false,
            #[cfg(test)]
            persist_failure: None,
        };
        if changed {
            store.persist()?;
        }
        Ok(store)
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// The owner-private run directory held by this store's live journal lock.
    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn current(&self) -> Option<&Phase> {
        self.journal
            .phases
            .iter()
            .find(|phase| phase.state != PhaseState::Completed)
    }

    /// Seals the target core of a durably completed run. The receipt carries
    /// no release data; reopening the run still compares the full
    /// [`RunBinding`] through [`Store::open`].
    pub fn completed_run_receipt(&self) -> Result<CompletedRunReceipt> {
        self.require_usable()?;
        if self.journal.outcome != RunOutcome::Completed {
            return Err(refused("the resize and install run is not complete"));
        }
        validate_journal(&self.journal)?;
        Ok(CompletedRunReceipt {
            run_id: self.journal.binding.run_id.clone(),
            target: self.journal.binding.target.clone(),
            journal_directory: self.directory.clone(),
        })
    }

    /// Binds the reviewed plan produced by `ios-plan`. It can be recorded
    /// once and can never be replaced by another plan on resume.
    pub fn bind_plan(&mut self, plan: PlanBinding) -> Result<()> {
        self.require_usable()?;
        require_sha(&plan.plan_id, "plan ID")?;
        require_sha(&plan.receipt_sha256, "plan receipt")?;
        let phase = self.current_required(Operation::IosPlan)?;
        if phase.state != PhaseState::Running {
            return Err(refused("the iOS plan is not running"));
        }
        match &self.journal.plan {
            Some(existing) if existing == &plan => return Ok(()),
            Some(_) => return Err(refused("the reviewed resize plan is already bound")),
            None => self.journal.plan = Some(plan),
        }
        self.persist()
    }

    /// Persists one exact approval for a storage mutation. The request hash
    /// must match the dispatch which consumes it.
    pub fn approve(&mut self, operation: Operation, approval: ApprovalBinding) -> Result<()> {
        self.require_usable()?;
        if !operation.mutation() {
            return Err(refused("this phase does not take a storage approval"));
        }
        require_sha(&approval.request_sha256, "approved request")?;
        require_sha(&approval.receipt_sha256, "approval receipt")?;
        self.require_active()?;
        self.require_plan()?;
        let phase = self.current_required_mut(operation)?;
        if phase.state != PhaseState::Pending {
            return Err(refused("the mutation is not awaiting approval"));
        }
        phase.approval = Some(approval);
        phase.state = PhaseState::Approved;
        self.persist()
    }

    /// Freezes the recovery ticket selected by `ios-collect-ticket`. P105
    /// table work accepts the allocated Linux layout only. A ticket which
    /// merely releases the tail stays outside the mutation gate.
    pub fn bind_ticket(&mut self, ticket: TicketBinding) -> Result<()> {
        self.require_usable()?;
        validate_ticket(&ticket)?;
        if self.require_plan()?.plan_id != ticket.resize_plan_id {
            return Err(Error::new(
                Code::DeviceChanged,
                "the recovery ticket belongs to another HFS resize plan",
            ));
        }
        let phase = self.current_required(Operation::IosCollectTicket)?;
        if !matches!(phase.state, PhaseState::Running | PhaseState::NeedsAction) {
            return Err(refused("the recovery ticket collection is not active"));
        }
        match &self.journal.ticket {
            Some(existing) if existing == &ticket => return Ok(()),
            Some(_) => return Err(refused("the recovery ticket is already bound")),
            None => self.journal.ticket = Some(ticket),
        }
        self.persist()
    }

    /// Freezes the exact P105 p3/p4 layout before the Orchard install Plan is
    /// dispatched. The binding can be replayed verbatim after a reconnect and
    /// cannot be replaced with another table or set of partition identities.
    pub fn bind_install_layout(&mut self, layout: InstallLayoutBinding) -> Result<()> {
        self.require_usable()?;
        validate_install_layout(&layout)?;
        validate_install_links(&layout, self.require_plan()?, self.require_ticket()?)?;
        match &self.journal.install_layout {
            Some(existing) if existing == &layout => return Ok(()),
            Some(_) => return Err(refused("the Orchard install layout is already bound")),
            None => {}
        }
        let phase = self.current_required(Operation::OrchardInstall)?;
        if phase.state != PhaseState::Pending || !phase.attempts.is_empty() {
            return Err(refused(
                "the Orchard install is not awaiting its exact layout",
            ));
        }
        self.journal.install_layout = Some(layout);
        self.persist()
    }

    /// Publishes dispatch intent before any external call. A mutation intent
    /// is mandatory and consumes an approval for the identical request.
    pub fn begin(&mut self, operation: Operation, dispatch: DispatchBinding) -> Result<()> {
        self.require_usable()?;
        validate_dispatch(operation, &dispatch)?;
        self.require_active()?;
        if operation.requires_plan() {
            self.require_plan()?;
        }
        if operation.requires_ticket() {
            self.require_ticket()?;
        }
        if operation == Operation::OrchardInstall {
            let layout = self.require_install_layout()?;
            if dispatch.request_sha256 != layout.plan_sha256 {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the Orchard install dispatch differs from its admitted Plan payload",
                ));
            }
        }
        if operation == Operation::LinuxApply
            && self.linux_preflight_identity()? != &dispatch.identity
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the Linux mutation identity differs from its completed preflight",
            ));
        }
        let expected_ledger = if operation.mutation() {
            let plan_id = self.mutation_plan_id(operation)?.to_owned();
            Some(mutation_ledger_key(
                &self.journal.binding,
                operation,
                &plan_id,
            )?)
        } else {
            None
        };
        if dispatch.ledger_key.as_deref() != expected_ledger.as_deref() {
            return Err(Error::new(
                Code::DeviceChanged,
                "the mutation ledger key differs from the qualified request",
            ));
        }
        let phase = self.current_required_mut(operation)?;
        if phase.attempts.len() >= MAX_ATTEMPTS {
            return Err(Error::new(
                Code::TooLarge,
                "the resize journal has too many attempts",
            ));
        }
        if operation.mutation() {
            if phase.state != PhaseState::Approved {
                return Err(refused("the mutation lacks its exact approval"));
            }
            let approval = phase.approval.as_ref().expect("approved phase");
            if approval.request_sha256 != dispatch.request_sha256 {
                return Err(refused("the mutation request differs from its approval"));
            }
            if dispatch.intent_sha256.is_none() {
                return Err(refused("the mutation lacks a durable dispatch intent"));
            }
            if phase
                .attempts
                .iter()
                .any(|attempt| attempt.dispatch.intent_sha256 == dispatch.intent_sha256)
            {
                return Err(refused(
                    "the mutation dispatch intent was already used by another attempt",
                ));
            }
            phase.state = PhaseState::Dispatching;
        } else {
            if !matches!(phase.state, PhaseState::Pending | PhaseState::NeedsAction) {
                return Err(refused(
                    "the phase cannot be started from its current state",
                ));
            }
            if dispatch.intent_sha256.is_some() {
                return Err(refused("a read-only phase carries mutation intent"));
            }
            phase.state = PhaseState::Running;
        }
        let approval = phase.approval.clone();
        phase.attempts.push(Attempt {
            approval,
            dispatch,
            terminal: None,
            status: None,
        });
        self.persist()
    }

    /// Starts a new Linux preflight after the recovery boot or session
    /// identity changes. Any approval for the prior identity is discarded.
    /// The new dispatch is journaled before the caller invokes the driver.
    pub fn repeat_linux_preflight(&mut self, dispatch: DispatchBinding) -> Result<()> {
        self.require_usable()?;
        validate_dispatch(Operation::LinuxPreflight, &dispatch)?;
        self.require_active()?;
        self.require_plan()?;
        self.require_ticket()?;
        self.current_required(Operation::LinuxApply)?;

        let preflight_index = self
            .journal
            .phases
            .iter()
            .position(|phase| phase.operation == Operation::LinuxPreflight)
            .expect("the fixed journal has a Linux preflight");
        let apply_index = self
            .journal
            .phases
            .iter()
            .position(|phase| phase.operation == Operation::LinuxApply)
            .expect("the fixed journal has a Linux mutation");
        let preflight = &self.journal.phases[preflight_index];
        let apply = &self.journal.phases[apply_index];
        if preflight.state != PhaseState::Completed
            || preflight.attempts.len() >= MAX_ATTEMPTS
            || !matches!(apply.state, PhaseState::Pending | PhaseState::Approved)
            || !apply.attempts.is_empty()
        {
            return Err(refused(
                "the Linux preflight cannot be repeated from the current state",
            ));
        }

        let apply = &mut self.journal.phases[apply_index];
        apply.approval = None;
        apply.state = PhaseState::Pending;
        let preflight = &mut self.journal.phases[preflight_index];
        preflight.state = PhaseState::Running;
        preflight.attempts.push(Attempt {
            approval: None,
            dispatch,
            terminal: None,
            status: None,
        });
        self.persist()
    }

    /// Stops the current phase before driver dispatch when recovery entry has
    /// an outcome which cannot be replayed safely. The route-entry ledger
    /// receipt binds the exact one-shot call and its retained evidence.
    pub fn block_entry(
        &mut self,
        operation: Operation,
        inspection: EntryInspectionBinding,
    ) -> Result<()> {
        self.require_usable()?;
        require_sha(&inspection.receipt_sha256, "entry inspection receipt")?;
        self.require_active()?;
        let phase = self.current_required_mut(operation)?;
        let allowed = if operation.mutation() {
            matches!(phase.state, PhaseState::Pending | PhaseState::Approved)
                && phase.attempts.last().is_none_or(|attempt| {
                    attempt.status.as_ref().map(|status| status.state)
                        == Some(RecordedMutationState::NotStarted)
                })
        } else {
            matches!(phase.state, PhaseState::Pending | PhaseState::NeedsAction)
                && phase.attempts.last().is_none_or(|attempt| {
                    attempt
                        .terminal
                        .as_ref()
                        .is_some_and(|terminal| terminal.outcome == TerminalOutcome::NeedsAction)
                })
        };
        if !allowed {
            return Err(refused(
                "the current phase has work which entry inspection cannot replace",
            ));
        }
        phase.entry_inspection = Some(inspection);
        phase.state = PhaseState::InspectionRequired;
        self.journal.outcome = RunOutcome::InspectionRequired;
        self.persist()
    }

    /// Attaches route-entry uncertainty to a mutation which was already
    /// stopped for status inspection. Once attached, the phase cannot return
    /// to dispatch through a later status response.
    pub fn attach_entry_inspection(
        &mut self,
        operation: Operation,
        inspection: EntryInspectionBinding,
    ) -> Result<()> {
        self.require_usable()?;
        require_sha(&inspection.receipt_sha256, "entry inspection receipt")?;
        if self.journal.outcome != RunOutcome::InspectionRequired || !operation.mutation() {
            return Err(refused(
                "entry inspection cannot attach to this resize phase",
            ));
        }
        let phase = self.current_required_mut(operation)?;
        if phase.state != PhaseState::InspectionRequired {
            return Err(refused("the mutation is not awaiting inspection"));
        }
        match &phase.entry_inspection {
            Some(existing) if existing == &inspection => return Ok(()),
            Some(_) => {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the retained entry inspection receipt changed",
                ))
            }
            None => phase.entry_inspection = Some(inspection),
        }
        self.persist()
    }

    /// Records the authenticated terminal receipt and advances the sequence
    /// only for a completed operation.
    pub fn finish(&mut self, operation: Operation, terminal: TerminalBinding) -> Result<()> {
        self.require_usable()?;
        validate_terminal(operation, &terminal)?;
        self.require_active()?;
        if terminal.outcome == TerminalOutcome::Ok
            && operation == Operation::IosPlan
            && self.journal.plan.is_none()
        {
            return Err(refused(
                "the completed iOS plan has no reviewed plan receipt",
            ));
        }
        if terminal.outcome == TerminalOutcome::Ok
            && operation == Operation::IosCollectTicket
            && self.journal.ticket.is_none()
        {
            return Err(refused(
                "the completed ticket collection has no allocated Linux layout",
            ));
        }
        let phase = self.current_required_mut(operation)?;
        let expected_state = if operation.mutation() {
            PhaseState::Dispatching
        } else {
            PhaseState::Running
        };
        if phase.state != expected_state {
            return Err(refused("the phase has no outstanding dispatch"));
        }
        let attempt = phase
            .attempts
            .last_mut()
            .ok_or_else(|| format_error("the phase has no dispatch evidence"))?;
        if attempt.terminal.is_some() {
            return Err(format_error("the phase has two terminal receipts"));
        }
        if attempt.dispatch.identity != terminal.identity {
            return Err(Error::new(
                Code::DeviceChanged,
                "the terminal identity differs from dispatch",
            ));
        }
        if let Some(mutation) = &terminal.mutation {
            if attempt.dispatch.ledger_key.as_deref() != Some(&mutation.ledger_key) {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the terminal mutation ledger differs from dispatch",
                ));
            }
        }
        attempt.terminal = Some(terminal.clone());
        match terminal.outcome {
            TerminalOutcome::Ok => {
                phase.state = PhaseState::Completed;
                phase.approval = None;
                self.advance_outcome();
            }
            TerminalOutcome::NeedsAction if !operation.mutation() => {
                phase.state = PhaseState::NeedsAction;
            }
            TerminalOutcome::NeedsAction => {
                phase.state = PhaseState::InspectionRequired;
                self.journal.outcome = RunOutcome::InspectionRequired;
            }
            TerminalOutcome::BlockedInspection => {
                phase.state = PhaseState::InspectionRequired;
                self.journal.outcome = RunOutcome::InspectionRequired;
            }
            TerminalOutcome::Failed if operation.mutation() => {
                phase.state = PhaseState::InspectionRequired;
                self.journal.outcome = RunOutcome::InspectionRequired;
            }
            TerminalOutcome::Failed => {
                phase.state = PhaseState::Failed;
                self.journal.outcome = RunOutcome::Failed;
            }
        }
        self.persist()
    }

    /// Applies an authenticated status receipt after an interrupted or
    /// inspection-blocked mutation. A not-started result clears the old
    /// approval, so any later dispatch needs a new explicit approval.
    pub fn resolve_mutation(
        &mut self,
        status: &MutationStatus,
        resolution: StatusResolutionBinding,
    ) -> Result<()> {
        self.require_usable()?;
        let operation = match status.operation.as_str() {
            "ios-shrink" => Operation::IosShrink,
            "linux-apply" => Operation::LinuxApply,
            _ => return Err(format_error("the status names another mutation")),
        };
        self.require_mutation_plan_id(operation, &status.plan_id)?;
        validate_status_shape(operation, status, &self.journal.binding.release)?;
        require_sha(&resolution.status_request_sha256, "status request")?;
        require_sha(
            &resolution.status_terminal_receipt_sha256,
            "status terminal receipt",
        )?;
        if self.journal.outcome != RunOutcome::InspectionRequired {
            return Err(refused("the mutation is not awaiting inspection"));
        }
        let phase = self.current_required_mut(operation)?;
        if phase.state != PhaseState::InspectionRequired {
            return Err(refused("the mutation is not awaiting inspection"));
        }
        if phase.entry_inspection.is_some() {
            return Err(refused(
                "the mutation recovery entry requires manual inspection",
            ));
        }
        let attempt = phase
            .attempts
            .last_mut()
            .ok_or_else(|| format_error("the interrupted mutation has no dispatch"))?;
        if attempt.status.is_some() {
            return Err(refused(
                "the mutation attempt already has a status resolution",
            ));
        }
        if attempt.dispatch.intent_sha256.as_deref() != Some(status.dispatch_intent_sha256.as_str())
            || attempt.dispatch.ledger_key.as_deref() != Some(status.ledger_key.as_str())
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the mutation status differs from the current dispatch intent",
            ));
        }
        if let Some(terminal) = &attempt.terminal {
            let evidence = terminal
                .mutation
                .as_ref()
                .ok_or_else(|| format_error("the mutation terminal lacks driver evidence"))?;
            if evidence.ledger_key != status.ledger_key
                || evidence.mutation_count != status.mutation_count
                || evidence.intent_receipt_sha256 != status.intent_receipt_sha256
                || evidence.terminal_receipt_sha256 != status.terminal_receipt_sha256
            {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the mutation status differs from retained driver evidence",
                ));
            }
        }
        attempt.status = Some(StatusBinding {
            dispatch_intent_sha256: status.dispatch_intent_sha256.clone(),
            plan_id: status.plan_id.clone(),
            status_request_sha256: resolution.status_request_sha256,
            status_terminal_receipt_sha256: resolution.status_terminal_receipt_sha256,
            mutation_count: status.mutation_count,
            state: status.state.into(),
            observation_sha256: status.observation_sha256.clone(),
            intent_receipt_sha256: status.intent_receipt_sha256.clone(),
            terminal_receipt_sha256: status.terminal_receipt_sha256.clone(),
            local_intent_sha256: status.local_intent_sha256.clone(),
            ledger_key: status.ledger_key.clone(),
            orchard_recovery_revision: status.orchard_recovery_revision.clone(),
            storage_fence_sha256: status.storage_fence_sha256.clone(),
            update_request_sha256: status.update_request_sha256.clone(),
            update_capabilities_sha256: status.update_capabilities_sha256.clone(),
            update_provider: status.update_provider.clone(),
            receipt_sha256: status.receipt_sha256.clone(),
        });
        match status.state {
            MutationState::NotStarted => {
                phase.state = PhaseState::Pending;
                phase.approval = None;
                self.journal.outcome = RunOutcome::Active;
            }
            MutationState::Completed => {
                phase.state = PhaseState::Completed;
                phase.approval = None;
                self.journal.outcome = RunOutcome::Active;
                self.advance_outcome();
            }
            MutationState::InspectionRequired => {}
        }
        self.persist()
    }

    fn current_required(&self, operation: Operation) -> Result<&Phase> {
        match self.current() {
            Some(phase) if phase.operation == operation => Ok(phase),
            _ => Err(refused("the requested phase is out of order")),
        }
    }

    fn current_required_mut(&mut self, operation: Operation) -> Result<&mut Phase> {
        let index = self
            .journal
            .phases
            .iter()
            .position(|phase| phase.state != PhaseState::Completed)
            .ok_or_else(|| refused("the resize and install sequence is complete"))?;
        if self.journal.phases[index].operation != operation {
            return Err(refused("the requested phase is out of order"));
        }
        Ok(&mut self.journal.phases[index])
    }

    fn require_active(&self) -> Result<()> {
        self.require_usable()?;
        if self.journal.outcome != RunOutcome::Active {
            return Err(refused("the resize journal is not active"));
        }
        Ok(())
    }

    fn require_usable(&self) -> Result<()> {
        if self.poisoned {
            return Err(refused(
                "the resize journal persistence failed; reopen its durable state",
            ));
        }
        Ok(())
    }

    fn require_plan(&self) -> Result<&PlanBinding> {
        self.journal
            .plan
            .as_ref()
            .ok_or_else(|| refused("the reviewed resize plan is not bound"))
    }

    fn require_mutation_plan_id(&self, operation: Operation, plan_id: &str) -> Result<()> {
        if self.mutation_plan_id(operation)? != plan_id {
            return Err(Error::new(
                Code::DeviceChanged,
                "the status receipt names another mutation plan",
            ));
        }
        Ok(())
    }

    fn mutation_plan_id(&self, operation: Operation) -> Result<&str> {
        match operation {
            Operation::IosShrink => Ok(&self.require_plan()?.plan_id),
            Operation::LinuxApply => Ok(&self.require_ticket()?.recovery_plan_id),
            _ => Err(refused("this phase has no mutation plan")),
        }
    }

    fn linux_preflight_identity(&self) -> Result<&IdentityBinding> {
        let phase = self
            .journal
            .phases
            .iter()
            .find(|phase| phase.operation == Operation::LinuxPreflight)
            .expect("the fixed journal has a Linux preflight");
        if phase.state != PhaseState::Completed {
            return Err(refused("the Linux preflight is not complete"));
        }
        phase
            .attempts
            .last()
            .and_then(|attempt| attempt.terminal.as_ref())
            .filter(|terminal| terminal.outcome == TerminalOutcome::Ok)
            .map(|terminal| &terminal.identity)
            .ok_or_else(|| format_error("the Linux preflight lacks completed identity evidence"))
    }

    fn require_ticket(&self) -> Result<&TicketBinding> {
        let ticket = self
            .journal
            .ticket
            .as_ref()
            .ok_or_else(|| refused("the allocated Linux recovery ticket is not bound"))?;
        validate_ticket(ticket)?;
        Ok(ticket)
    }

    fn require_install_layout(&self) -> Result<&InstallLayoutBinding> {
        let layout = self
            .journal
            .install_layout
            .as_ref()
            .ok_or_else(|| refused("the exact P105 install layout is not bound"))?;
        validate_install_layout(layout)?;
        validate_install_links(layout, self.require_plan()?, self.require_ticket()?)?;
        Ok(layout)
    }

    fn advance_outcome(&mut self) {
        if self
            .journal
            .phases
            .iter()
            .all(|phase| phase.state == PhaseState::Completed)
        {
            self.journal.outcome = RunOutcome::Completed;
        } else {
            self.journal.outcome = RunOutcome::Active;
        }
    }

    #[cfg(test)]
    fn fail_next_persist_at(&mut self, stage: PersistStage) {
        self.persist_failure = Some(stage);
    }

    #[cfg(test)]
    pub(super) fn fail_next_persist_for_test(&mut self) {
        self.fail_next_persist_at(PersistStage::TempFsync);
    }

    fn persist(&mut self) -> Result<()> {
        self.require_usable()?;
        #[cfg(test)]
        let fail_at = self.persist_failure.take();
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary =
            self.directory
                .join(format!(".journal.{}.{}.tmp", std::process::id(), sequence));
        let result = (|| {
            validate_journal(&self.journal)?;
            let bytes = encode(&self.journal)?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(Error::new(
                    Code::TooLarge,
                    "the resize journal exceeds its size limit",
                ));
            }
            let target = self.directory.join(JOURNAL);
            let mut file = create_private(&temporary)?;
            file.write_all(&bytes).context(temporary.display())?;
            file.sync_all().context(temporary.display())?;
            #[cfg(test)]
            inject_persist_failure(fail_at, PersistStage::TempFsync)?;
            validate_private_file(&temporary, &file, bytes.len() as u64)?;
            fs::rename(&temporary, &target).context(target.display())?;
            #[cfg(test)]
            inject_persist_failure(fail_at, PersistStage::Rename)?;
            sync_dir(&self.directory)?;
            #[cfg(test)]
            inject_persist_failure(fail_at, PersistStage::DirectoryFsync)?;
            let written = read_bounded(&target)?;
            #[cfg(test)]
            inject_persist_failure(fail_at, PersistStage::Readback)?;
            let decoded = decode(&written)?;
            if decoded != self.journal {
                return Err(format_error("the durable resize journal changed"));
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
            self.poisoned = true;
        }
        result
    }
}

#[cfg(test)]
fn inject_persist_failure(fail_at: Option<PersistStage>, stage: PersistStage) -> Result<()> {
    if fail_at == Some(stage) {
        return Err(Error::new(
            Code::Io,
            format!("injected resize journal persistence failure after {stage:?}"),
        ));
    }
    Ok(())
}

/// Computes the driver's stable mutation ledger key from the qualified
/// request fields. The target shape and canonical JSON match resize-hfs.
pub fn mutation_ledger_key(
    binding: &RunBinding,
    operation: Operation,
    plan_id: &str,
) -> Result<String> {
    validate_binding(binding)?;
    require_sha(plan_id, "mutation plan ID")?;
    let target_bytes = match operation {
        Operation::IosShrink => json!(IOS_SHRINK_BYTES),
        Operation::LinuxApply => Value::Null,
        _ => return Err(refused("this phase has no mutation ledger key")),
    };
    let value = json!({
        "protocol": 1,
        "target": {
            "ecid": binding.target.ecid,
            "board": binding.target.board,
            "product": binding.target.product,
            "build": binding.target.ios_build,
            "capacity_bytes": binding.target.capacity_bytes,
        },
        "operation": operation.as_str(),
        "plan_id": plan_id,
        "target_bytes": target_bytes,
    });
    Ok(hex_digest(&canonical_bytes(&value)?))
}

pub(super) fn validate_journal(journal: &Journal) -> Result<()> {
    validate_binding(&journal.binding)?;
    if let Some(plan) = &journal.plan {
        require_sha(&plan.plan_id, "plan ID")?;
        require_sha(&plan.receipt_sha256, "plan receipt")?;
    }
    if let Some(ticket) = &journal.ticket {
        validate_ticket(ticket)?;
        if journal
            .plan
            .as_ref()
            .is_some_and(|plan| plan.plan_id != ticket.resize_plan_id)
        {
            return Err(format_error(
                "the saved recovery ticket belongs to another HFS resize plan",
            ));
        }
    }
    if let Some(layout) = &journal.install_layout {
        validate_install_layout(layout)?;
        validate_install_links(
            layout,
            journal
                .plan
                .as_ref()
                .ok_or_else(|| format_error("the install layout has no HFS plan"))?,
            journal
                .ticket
                .as_ref()
                .ok_or_else(|| format_error("the install layout has no recovery ticket"))?,
        )?;
    }
    if journal.phases.len() != OPERATIONS.len() {
        return Err(format_error("the resize journal has another phase count"));
    }
    let mut found_current = false;
    for (phase, expected) in journal.phases.iter().zip(OPERATIONS) {
        if phase.operation != expected || phase.attempts.len() > MAX_ATTEMPTS {
            return Err(format_error("the resize journal phases are invalid"));
        }
        if found_current && phase.state == PhaseState::Completed {
            return Err(format_error(
                "the resize journal completes phases out of order",
            ));
        }
        if found_current
            && (phase.state != PhaseState::Pending
                || phase.approval.is_some()
                || !phase.attempts.is_empty()
                || phase.entry_inspection.is_some())
        {
            return Err(format_error(
                "a later resize phase contains premature evidence",
            ));
        }
        found_current |= phase.state != PhaseState::Completed;
        if phase.approval.is_some() && !phase.operation.mutation() {
            return Err(format_error("a read-only phase has a storage approval"));
        }
        if let Some(approval) = &phase.approval {
            require_sha(&approval.request_sha256, "approved request")?;
            require_sha(&approval.receipt_sha256, "approval receipt")?;
        }
        if phase.state != PhaseState::InspectionRequired && phase.entry_inspection.is_some() {
            return Err(format_error(
                "entry inspection evidence is attached to an active phase",
            ));
        }
        let expected_plan_id = if phase.operation.mutation() && !phase.attempts.is_empty() {
            Some(match phase.operation {
                Operation::IosShrink => {
                    &journal
                        .plan
                        .as_ref()
                        .ok_or_else(|| format_error("the iOS mutation has no HFS plan"))?
                        .plan_id
                }
                Operation::LinuxApply => {
                    &journal
                        .ticket
                        .as_ref()
                        .ok_or_else(|| format_error("the Linux mutation has no recovery ticket"))?
                        .recovery_plan_id
                }
                _ => unreachable!("only mutation phases reach this branch"),
            })
        } else {
            None
        };
        let expected_ledger = expected_plan_id
            .map(|plan_id| mutation_ledger_key(&journal.binding, phase.operation, plan_id))
            .transpose()?;
        let mut mutation_intents = std::collections::BTreeSet::new();
        for (index, attempt) in phase.attempts.iter().enumerate() {
            validate_dispatch(phase.operation, &attempt.dispatch)?;
            if phase.operation == Operation::OrchardInstall
                && journal
                    .install_layout
                    .as_ref()
                    .is_none_or(|layout| attempt.dispatch.request_sha256 != layout.plan_sha256)
            {
                return Err(format_error(
                    "a saved Orchard install dispatch differs from its admitted Plan payload",
                ));
            }
            if attempt.dispatch.ledger_key.as_deref() != expected_ledger.as_deref() {
                return Err(format_error(
                    "a saved mutation ledger differs from the qualified request",
                ));
            }
            match (&attempt.approval, phase.operation.mutation()) {
                (Some(approval), true) => {
                    require_sha(&approval.request_sha256, "approved request")?;
                    require_sha(&approval.receipt_sha256, "approval receipt")?;
                    if approval.request_sha256 != attempt.dispatch.request_sha256
                        || attempt.dispatch.intent_sha256.is_none()
                    {
                        return Err(format_error(
                            "a mutation attempt differs from its approval or intent",
                        ));
                    }
                }
                (None, false) if attempt.dispatch.intent_sha256.is_none() => {}
                _ => {
                    return Err(format_error(
                        "a resize attempt has the wrong approval or intent shape",
                    ));
                }
            }
            if let Some(intent) = attempt.dispatch.intent_sha256.as_deref() {
                if !mutation_intents.insert(intent) {
                    return Err(format_error(
                        "a mutation dispatch intent appears more than once",
                    ));
                }
            }
            if let Some(terminal) = &attempt.terminal {
                validate_terminal(phase.operation, terminal)?;
                if terminal.identity != attempt.dispatch.identity {
                    return Err(format_error(
                        "a terminal identity differs from its dispatch",
                    ));
                }
                if terminal.mutation.as_ref().is_some_and(|mutation| {
                    attempt.dispatch.ledger_key.as_deref() != Some(mutation.ledger_key.as_str())
                }) {
                    return Err(format_error(
                        "a terminal mutation ledger differs from its dispatch",
                    ));
                }
            }
            if let Some(status) = &attempt.status {
                validate_recorded_status(
                    phase.operation,
                    status,
                    expected_plan_id
                        .ok_or_else(|| format_error("a mutation status has no selected plan"))?,
                    &journal.binding.release,
                )?;
                if attempt
                    .terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.outcome == TerminalOutcome::Ok)
                {
                    return Err(format_error(
                        "a completed mutation terminal also has a status resolution",
                    ));
                }
                if attempt.dispatch.intent_sha256.as_deref()
                    != Some(status.dispatch_intent_sha256.as_str())
                    || attempt.dispatch.ledger_key.as_deref() != Some(status.ledger_key.as_str())
                {
                    return Err(format_error(
                        "a saved status differs from its mutation attempt",
                    ));
                }
                if let Some(terminal) = &attempt.terminal {
                    let evidence = terminal
                        .mutation
                        .as_ref()
                        .ok_or_else(|| format_error("a status terminal lacks mutation evidence"))?;
                    if evidence.mutation_count != status.mutation_count
                        || evidence.ledger_key != status.ledger_key
                        || evidence.intent_receipt_sha256 != status.intent_receipt_sha256
                        || evidence.terminal_receipt_sha256 != status.terminal_receipt_sha256
                    {
                        return Err(format_error(
                            "a saved status differs from retained driver evidence",
                        ));
                    }
                }
            }
            if index + 1 != phase.attempts.len() {
                if phase.operation.mutation() {
                    if attempt.status.as_ref().map(|status| status.state)
                        != Some(RecordedMutationState::NotStarted)
                    {
                        return Err(format_error(
                            "an earlier mutation attempt was not proved unstarted",
                        ));
                    }
                } else if attempt.terminal.as_ref().is_some_and(|terminal| {
                    terminal.outcome != TerminalOutcome::NeedsAction
                        && !(phase.operation == Operation::LinuxPreflight
                            && terminal.outcome == TerminalOutcome::Ok)
                }) {
                    return Err(format_error(
                        "an earlier read-only attempt has a terminal stop outcome",
                    ));
                }
            }
        }
        validate_phase_state(phase)?;
    }
    let linux_preflight = &journal.phases[5];
    let linux_apply = &journal.phases[6];
    if !linux_apply.attempts.is_empty() {
        let identity = linux_preflight
            .attempts
            .last()
            .and_then(|attempt| attempt.terminal.as_ref())
            .filter(|terminal| {
                linux_preflight.state == PhaseState::Completed
                    && terminal.outcome == TerminalOutcome::Ok
            })
            .map(|terminal| &terminal.identity)
            .ok_or_else(|| {
                format_error("the Linux mutation has no completed preflight identity")
            })?;
        if linux_apply
            .attempts
            .iter()
            .any(|attempt| &attempt.dispatch.identity != identity)
        {
            return Err(format_error(
                "a saved Linux mutation identity differs from its completed preflight",
            ));
        }
    }
    let complete = journal
        .phases
        .iter()
        .all(|phase| phase.state == PhaseState::Completed);
    if (journal.outcome == RunOutcome::Completed) != complete {
        return Err(format_error("the resize journal outcome is inconsistent"));
    }
    if journal.outcome == RunOutcome::InspectionRequired
        && !journal
            .phases
            .iter()
            .any(|phase| phase.state == PhaseState::InspectionRequired)
    {
        return Err(format_error("the resize journal has no inspection phase"));
    }
    if journal.outcome == RunOutcome::Failed
        && !journal
            .phases
            .iter()
            .any(|phase| phase.state == PhaseState::Failed)
    {
        return Err(format_error("the resize journal has no failed phase"));
    }
    if journal.outcome == RunOutcome::Active
        && journal.phases.iter().any(|phase| {
            matches!(
                phase.state,
                PhaseState::InspectionRequired | PhaseState::Failed
            )
        })
    {
        return Err(format_error(
            "the active resize journal contains a stop state",
        ));
    }
    let plan_needed = journal.phases[1].state == PhaseState::Completed
        || journal.phases[2..]
            .iter()
            .any(|phase| phase.state != PhaseState::Pending || !phase.attempts.is_empty());
    if plan_needed && journal.plan.is_none() {
        return Err(format_error(
            "the resize journal is missing its reviewed plan",
        ));
    }
    let ticket_needed = journal.phases[3].state == PhaseState::Completed
        || journal.phases[4..]
            .iter()
            .any(|phase| phase.state != PhaseState::Pending || !phase.attempts.is_empty());
    if ticket_needed && journal.ticket.is_none() {
        return Err(format_error(
            "the resize journal is missing its allocated Linux ticket",
        ));
    }
    let install_needed = journal.phases[8].entry_inspection.is_none()
        && (journal.phases[8].state != PhaseState::Pending
            || !journal.phases[8].attempts.is_empty());
    if install_needed && journal.install_layout.is_none() {
        return Err(format_error(
            "the resize journal is missing its exact P105 install layout",
        ));
    }
    if journal.install_layout.is_some()
        && journal.phases[..8]
            .iter()
            .any(|phase| phase.state != PhaseState::Completed)
    {
        return Err(format_error(
            "the P105 install layout was bound before its prerequisite phases",
        ));
    }
    Ok(())
}

fn validate_phase_state(phase: &Phase) -> Result<()> {
    let last = phase.attempts.last();
    match phase.state {
        PhaseState::Pending => {
            if phase.approval.is_some() {
                return Err(format_error("a pending mutation retains an approval"));
            }
            let valid_last = if phase.operation.mutation() {
                last.is_none_or(|attempt| {
                    attempt.status.as_ref().map(|status| status.state)
                        == Some(RecordedMutationState::NotStarted)
                })
            } else {
                last.is_none_or(|attempt| attempt.terminal.is_none())
            };
            if !valid_last {
                return Err(format_error("the pending resize phase has terminal work"));
            }
        }
        PhaseState::Approved => {
            if !phase.operation.mutation()
                || phase.approval.is_none()
                || last.is_some_and(|attempt| {
                    attempt.status.as_ref().map(|status| status.state)
                        != Some(RecordedMutationState::NotStarted)
                })
            {
                return Err(format_error("the approved resize phase is invalid"));
            }
        }
        PhaseState::Running => {
            if phase.operation.mutation() || last.is_none_or(|attempt| attempt.terminal.is_some()) {
                return Err(format_error("the running resize phase is invalid"));
            }
        }
        PhaseState::Dispatching => {
            if !phase.operation.mutation()
                || phase.approval.is_none()
                || last.is_none_or(|attempt| {
                    attempt.terminal.is_some()
                        || attempt.status.is_some()
                        || attempt.approval != phase.approval
                })
            {
                return Err(format_error("the dispatching mutation is invalid"));
            }
        }
        PhaseState::NeedsAction => {
            if phase.operation.mutation()
                || last.is_none_or(|attempt| {
                    attempt
                        .terminal
                        .as_ref()
                        .is_none_or(|terminal| terminal.outcome != TerminalOutcome::NeedsAction)
                })
            {
                return Err(format_error("the action-waiting resize phase is invalid"));
            }
        }
        PhaseState::Completed => {
            if phase.approval.is_some()
                || last.is_none_or(|attempt| {
                    let terminal_ok = attempt
                        .terminal
                        .as_ref()
                        .is_some_and(|terminal| terminal.outcome == TerminalOutcome::Ok);
                    let status_ok = attempt
                        .status
                        .as_ref()
                        .is_some_and(|status| status.state == RecordedMutationState::Completed);
                    !terminal_ok && !status_ok
                })
            {
                return Err(format_error("the completed resize phase lacks evidence"));
            }
        }
        PhaseState::InspectionRequired => {
            let existing_valid = if phase.operation.mutation() {
                phase.approval.is_some()
                    && last.is_some_and(|attempt| {
                        attempt.approval == phase.approval
                            && !attempt
                                .terminal
                                .as_ref()
                                .is_some_and(|terminal| terminal.outcome == TerminalOutcome::Ok)
                            && attempt.status.as_ref().is_none_or(|status| {
                                status.state == RecordedMutationState::InspectionRequired
                            })
                    })
            } else {
                phase.approval.is_none()
                    && last.is_some_and(|attempt| {
                        attempt.terminal.as_ref().is_some_and(|terminal| {
                            terminal.outcome == TerminalOutcome::BlockedInspection
                        })
                    })
            };
            let entry_receipt_valid = phase.entry_inspection.as_ref().is_some_and(|inspection| {
                require_sha(&inspection.receipt_sha256, "entry inspection receipt").is_ok()
            });
            let entry_only_valid = entry_receipt_valid
                && if phase.operation.mutation() {
                    phase.attempts.last().is_none_or(|attempt| {
                        attempt.status.as_ref().map(|status| status.state)
                            == Some(RecordedMutationState::NotStarted)
                    })
                } else {
                    phase.approval.is_none()
                        && phase.attempts.last().is_none_or(|attempt| {
                            attempt.terminal.as_ref().is_some_and(|terminal| {
                                terminal.outcome == TerminalOutcome::NeedsAction
                            })
                        })
                };
            let valid = if phase.entry_inspection.is_some() {
                entry_only_valid
                    || (phase.operation.mutation() && entry_receipt_valid && existing_valid)
            } else {
                existing_valid
            };
            if !valid {
                return Err(format_error("the inspection phase evidence is invalid"));
            }
        }
        PhaseState::Failed => {
            if phase.operation.mutation()
                || phase.approval.is_some()
                || last.is_none_or(|attempt| {
                    attempt
                        .terminal
                        .as_ref()
                        .is_none_or(|terminal| terminal.outcome != TerminalOutcome::Failed)
                })
            {
                return Err(format_error("the failed resize phase lacks evidence"));
            }
        }
    }
    Ok(())
}

fn validate_binding(binding: &RunBinding) -> Result<()> {
    if !canonical_uuid(&binding.run_id) {
        return Err(format_error("the resize run ID is not a canonical UUID"));
    }
    validate_target_binding(&binding.target)?;
    validate_board_data_binding(&binding.board_data)?;
    for (digest, name) in [
        (&binding.release.index_sha256, "release index"),
        (&binding.release.archive_sha256, "release archive"),
        (&binding.release.manifest_sha256, "release manifest"),
        (&binding.release.storage_fence_sha256, "storage fence"),
    ] {
        require_sha(digest, name)?;
    }
    for (revision, name) in [
        (&binding.release.source_revision, "source revision"),
        (&binding.release.driver_revision, "driver revision"),
        (
            &binding.release.orchard_recovery_revision,
            "Orchard recovery revision",
        ),
    ] {
        require_revision(revision, name)?;
    }
    validate_routes(binding)?;
    if binding.routes.linux.orchard_revision != binding.release.orchard_recovery_revision
        || binding.routes.linux.storage_fence.sha256 != binding.release.storage_fence_sha256
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the Linux recovery route differs from the pinned release",
        ));
    }
    Ok(())
}

fn validate_board_data_binding(binding: &BoardDataBinding) -> Result<()> {
    require_sha(&binding.inventory_sha256, "board-data inventory")?;
    if binding.file_count == 0
        || binding.file_count > crate::board_data_snapshot::MAX_FILES as u64
        || binding.total_bytes == 0
        || binding.total_bytes > 256 << 20
    {
        return Err(format_error("the board-data receipt has an invalid size"));
    }
    match &binding.source {
        BoardDataSourceBinding::Explicit { inventory_sha256 } => {
            require_sha(inventory_sha256, "explicit board-data inventory")?;
            if inventory_sha256 != &binding.inventory_sha256 {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the explicit board-data source differs from its frozen inventory",
                ));
            }
        }
        BoardDataSourceBinding::Archive { bytes, sha256 } => {
            require_sha(sha256, "board-data archive")?;
            if *bytes == 0 || *bytes > 256 << 20 {
                return Err(format_error("the board-data archive has an invalid size"));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_target_binding(target: &TargetBinding) -> Result<()> {
    require_plain(&target.board, 1, 32, "board")?;
    require_plain(&target.hardware_model, 1, 32, "hardware model")?;
    require_plain(&target.product, 1, 32, "product")?;
    require_plain(&target.ios_build, 1, 32, "iOS build")?;
    if !canonical_ecid(&target.ecid) || target.capacity_bytes == 0 {
        return Err(format_error("the resize target identity is invalid"));
    }
    if target.board != "p105"
        || target.hardware_model != "p105ap"
        || target.product != "iPad2,5"
        || target.ios_build != "13G36"
        || target.capacity_bytes != 64_000_000_000
    {
        return Err(format_error(
            "the resize target is not the qualified P105 configuration",
        ));
    }
    Ok(())
}

fn validate_routes(binding: &RunBinding) -> Result<()> {
    let routes = &binding.routes;
    require_route_text(&routes.native.name, 1, 64, "native route name")?;
    if routes.native.name != "p105-resize-native" {
        return Err(format_error("the native resize route name is invalid"));
    }
    require_route_text(
        &routes.native.provider.repository,
        1,
        256,
        "native provider repository",
    )?;
    require_revision(&routes.native.provider.revision, "native provider revision")?;
    require_sha(
        &routes.native.launch_contract_sha256,
        "native launch contract",
    )?;
    validate_content(&routes.native.provider.index, "native provider index")?;
    validate_content(&routes.native.provider.archive, "native provider archive")?;
    require_sha(
        &routes.native.provider.manifest_sha256,
        "native provider manifest",
    )?;
    validate_typed_member(
        &routes.native.provider.materializer,
        "bin/materialize-native",
        0o755,
        "native provider materializer",
    )?;
    validate_typed_member(
        &routes.native.provider.recipe,
        "recipe/p105-13G36.json",
        0o644,
        "native provider recipe",
    )?;
    validate_typed_member(
        &routes.native.materialization.request,
        "native/materialize-request.json",
        0o600,
        "native materialization request",
    )?;
    validate_typed_member(
        &routes.native.materialization.manifest,
        "native/materialized/MANIFEST.json",
        0o600,
        "native materialization manifest",
    )?;
    let suffix = run_suffix(&binding.run_id).expect("validated run UUID");
    validate_native_public_key(
        &routes.native.materialization.client_public,
        108,
        &format!("orchard-p105-client-{suffix}"),
        "native client public key",
    )?;
    validate_native_public_key(
        &routes.native.materialization.host_public,
        106,
        &format!("orchard-p105-host-{suffix}"),
        "native host public key",
    )?;
    if routes.native.materialization.client_public.blob_sha256
        != routes.linux.authorized_key_blob_sha256
    {
        return Err(format_error(
            "the native and Linux recovery routes use different client keys",
        ));
    }
    validate_typed_member(
        &routes.native.launcher,
        "bin/launch-native",
        0o755,
        "native launcher",
    )?;
    validate_typed_member(
        &routes.native.host_key,
        "etc/ssh/ssh_host_ed25519_key.pub",
        0o644,
        "native host key",
    )?;
    if routes.native.host_key.bytes != routes.native.materialization.host_public.bytes
        || routes.native.host_key.sha256 != routes.native.materialization.host_public.sha256
    {
        return Err(format_error(
            "the materialized native host key differs from its route receipt",
        ));
    }
    validate_typed_member(
        &routes.native.inputs.ios_kloader,
        "inputs/kloader",
        0o755,
        "native iOS kloader",
    )?;
    for (member, path, name) in [
        (
            &routes.native.inputs.ibss_raw,
            "inputs/iBSS.raw",
            "native raw iBSS",
        ),
        (
            &routes.native.inputs.ibec_raw,
            "inputs/iBEC.raw",
            "native raw iBEC",
        ),
        (
            &routes.native.inputs.ramdisk,
            "inputs/ramdisk.dmg",
            "native ramdisk",
        ),
    ] {
        let mode = if path == "inputs/ramdisk.dmg" {
            0o600
        } else {
            0o644
        };
        validate_typed_member(member, path, mode, name)?;
    }
    for (member, path, name) in [
        (
            &routes.native.inputs.devicetree_img3,
            "inputs/devicetree.img3",
            "native device tree IMG3",
        ),
        (
            &routes.native.inputs.kernelcache_img3,
            "inputs/kernelcache.img3",
            "native kernelcache IMG3",
        ),
        (
            &routes.native.inputs.recovery_marker,
            "inputs/recovery-marker",
            "native recovery marker",
        ),
    ] {
        validate_typed_member(member, path, 0o644, name)?;
    }
    if routes.native.inputs.ibec_raw.bytes != 282_624
        || routes.native.inputs.ibec_raw.sha256
            != "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
    {
        return Err(format_error("the native raw iBEC receipt is unqualified"));
    }
    require_sha(&routes.native.boot_payload_sha256, "native boot payload")?;
    if routes.native.boot_payload_sha256 != native_boot_payload_sha256(binding)? {
        return Err(format_error(
            "the native boot payload digest differs from its bound receipts",
        ));
    }

    require_route_text(&routes.linux.name, 1, 64, "Linux route name")?;
    if routes.linux.name != "p105-resize-linux" {
        return Err(format_error("the Linux resize route name is invalid"));
    }
    require_route_text(
        &routes.linux.orchard_repository,
        1,
        256,
        "Linux Orchard repository",
    )?;
    if routes.linux.orchard_repository != "OrchardLinux/orchard" {
        return Err(format_error("the Linux Orchard repository is invalid"));
    }
    require_revision(&routes.linux.orchard_revision, "Linux Orchard revision")?;
    for (content, name) in [
        (&routes.linux.index, "Linux Orchard index"),
        (&routes.linux.release, "Linux Orchard release"),
        (&routes.linux.platform_layer, "Linux ARM platform layer"),
        (&routes.linux.install_tools, "Linux install tools"),
        (&routes.linux.m1n1, "Linux m1n1"),
    ] {
        validate_content(content, name)?;
    }
    require_revision(&routes.linux.m1n1_revision, "Linux m1n1 revision")?;
    require_sha(&routes.linux.m1n1_source_key, "Linux m1n1 source key")?;
    validate_typed_member(
        &routes.linux.devicetree,
        "boot/p105.dtb",
        0o644,
        "Linux device tree",
    )?;
    validate_typed_member(
        &routes.linux.storage_fence,
        "install/storage-fence",
        0o755,
        "Linux storage fence",
    )?;
    validate_typed_member(
        &routes.linux.authorized_keys,
        "install/authorized_keys",
        0o600,
        "Linux authorized keys",
    )?;
    require_sha(
        &routes.linux.authorized_key_blob_sha256,
        "Linux authorized key blob",
    )?;
    require_sha(&routes.linux.boot_payload_sha256, "Linux boot payload")?;
    if routes.linux.boot_payload_sha256 != linux_boot_payload_sha256(binding)? {
        return Err(format_error(
            "the Linux boot payload digest differs from its bound receipts",
        ));
    }
    Ok(())
}

fn validate_native_public_key(
    key: &NativePublicKeyBinding,
    bytes: u64,
    comment: &str,
    name: &str,
) -> Result<()> {
    if key.algorithm != "ssh-ed25519" || key.bytes != bytes || key.comment != comment {
        return Err(format_error(format!("the {name} contract is invalid")));
    }
    require_sha(&key.sha256, name)?;
    require_sha(&key.blob_sha256, &format!("{name} blob"))
}

/// Recomputes the canonical digest of every byte-bearing native boot role.
/// Both materialization verification and journal reopen use this function.
pub fn native_boot_payload_sha256(binding: &RunBinding) -> Result<String> {
    native_route_boot_payload_sha256(&binding.target, &binding.routes.native)
}

/// Recomputes an authenticated P105 native route before it is joined to the
/// Linux route in a complete run binding.
pub fn native_route_boot_payload_sha256(
    target: &TargetBinding,
    native: &NativeRouteBinding,
) -> Result<String> {
    let value = json!({
        "kind": "resize-hfs.native-boot-payload.v1",
        "schema": 1,
        "route": {
            "name": native.name,
            "protocol": 1,
        },
        "provider": {
            "archive_sha256": native.provider.archive.sha256,
            "manifest_sha256": native.provider.manifest_sha256,
            "repository": native.provider.repository,
            "revision": native.provider.revision,
        },
        "launch_contract_sha256": native.launch_contract_sha256,
        "target": target,
        "client_public_key_sha256": native.materialization.client_public.sha256,
        "host_public_key_sha256": native.materialization.host_public.sha256,
        "members": {
            "ios_kloader": native.inputs.ios_kloader,
            "ibss_raw": native.inputs.ibss_raw,
            "ibec_raw": native.inputs.ibec_raw,
            "ramdisk": native.inputs.ramdisk,
            "devicetree_img3": native.inputs.devicetree_img3,
            "kernelcache_img3": native.inputs.kernelcache_img3,
            "recovery_marker": native.inputs.recovery_marker,
        },
    });
    Ok(hex_digest(&canonical_bytes(&value)?))
}

/// Recomputes the authenticated P105 Linux recovery payload identity.
pub fn linux_boot_payload_sha256(binding: &RunBinding) -> Result<String> {
    linux_route_boot_payload_sha256(&binding.target, &binding.routes.linux)
}

/// Recomputes an authenticated P105 Linux route before it has been joined
/// to the native route in a complete run binding.
pub fn linux_route_boot_payload_sha256(
    target: &TargetBinding,
    linux: &LinuxRouteBinding,
) -> Result<String> {
    let value = json!({
        "kind": "orchard.p105-resize-linux-boot-payload.v1",
        "schema": 1,
        "route": {
            "name": linux.name,
            "protocol": 1,
        },
        "provider": {
            "repository": linux.orchard_repository,
            "revision": linux.orchard_revision,
        },
        "target": target,
        "client_public_key_blob_sha256": linux.authorized_key_blob_sha256,
        "artifacts": {
            "index": linux.index,
            "release": linux.release,
            "platform_layer": linux.platform_layer,
            "install_tools": linux.install_tools,
            "m1n1": linux.m1n1,
        },
        "m1n1": {
            "revision": linux.m1n1_revision,
            "source_key": linux.m1n1_source_key,
        },
        "members": {
            "devicetree": linux.devicetree,
            "storage_fence": linux.storage_fence,
            "authorized_keys": linux.authorized_keys,
        },
    });
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn canonical_uuid(value: &str) -> bool {
    if value.len() != 36
        || value.as_bytes().get(8) != Some(&b'-')
        || value.as_bytes().get(13) != Some(&b'-')
        || value.as_bytes().get(18) != Some(&b'-')
        || value.as_bytes().get(23) != Some(&b'-')
    {
        return false;
    }
    value.bytes().enumerate().all(|(index, byte)| {
        matches!(index, 8 | 13 | 18 | 23) || byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
    })
}

fn run_suffix(run_id: &str) -> Option<String> {
    canonical_uuid(run_id).then(|| {
        run_id
            .bytes()
            .filter(|byte| *byte != b'-')
            .take(6)
            .map(char::from)
            .collect()
    })
}

fn validate_content(receipt: &ContentReceipt, name: &str) -> Result<()> {
    require_route_text(&receipt.url, 1, 2048, name)?;
    if receipt.bytes == 0 {
        return Err(format_error(format!("the resize {name} is empty")));
    }
    require_sha(&receipt.sha256, name)
}

fn validate_member(receipt: &MemberReceipt, name: &str) -> Result<()> {
    require_route_text(&receipt.path, 1, 256, name)?;
    let normalized = receipt.path.trim_start_matches('/');
    if normalized.is_empty()
        || normalized.contains("//")
        || normalized.contains('\\')
        || normalized
            .split('/')
            .any(|component| matches!(component, "." | ".."))
        || receipt.bytes == 0
        || receipt.mode == 0
        || receipt.mode & !0o777 != 0
    {
        return Err(format_error(format!("the resize {name} member is invalid")));
    }
    require_sha(&receipt.sha256, name)
}

fn validate_typed_member(receipt: &MemberReceipt, path: &str, mode: u32, name: &str) -> Result<()> {
    validate_member(receipt, name)?;
    if receipt.path != path || receipt.mode != mode {
        return Err(format_error(format!(
            "the resize {name} member path or mode is invalid"
        )));
    }
    Ok(())
}

fn require_route_text(value: &str, min: usize, max: usize, name: &str) -> Result<()> {
    if !(min..=max).contains(&value.len())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"')
    {
        return Err(format_error(format!("the resize {name} is invalid")));
    }
    Ok(())
}

fn validate_dispatch(operation: Operation, dispatch: &DispatchBinding) -> Result<()> {
    require_sha(&dispatch.request_sha256, "dispatch request")?;
    if let Some(intent) = &dispatch.intent_sha256 {
        require_sha(intent, "dispatch intent")?;
    }
    if let Some(ledger_key) = &dispatch.ledger_key {
        require_sha(ledger_key, "mutation ledger key")?;
    }
    validate_identity(&dispatch.identity, operation.requires_boot_identity())?;
    if operation.mutation() {
        if dispatch.intent_sha256.is_none() || dispatch.ledger_key.is_none() {
            return Err(format_error(
                "the mutation dispatch lacks intent or ledger evidence",
            ));
        }
    } else if dispatch.intent_sha256.is_some() || dispatch.ledger_key.is_some() {
        return Err(format_error(
            "a read-only dispatch carries mutation evidence",
        ));
    }
    Ok(())
}

fn validate_ticket(ticket: &TicketBinding) -> Result<()> {
    require_sha(&ticket.ticket_sha256, "recovery ticket")?;
    require_sha(&ticket.layout_sha256, "recovery layout")?;
    require_sha(&ticket.resize_plan_id, "HFS resize plan ID")?;
    require_sha(&ticket.recovery_plan_id, "LwVM recovery plan ID")?;
    require_sha(&ticket.before_header_sha256, "recovery preimage header")?;
    require_sha(&ticket.allocated_header_sha256, "allocated recovery header")?;
    require_sha(&ticket.volume_identity_sha256, "HFS volume identity")?;
    if ticket.layout_class != "p105-allocated"
        || ticket.space != "linux"
        || !ticket.created_linux
        || ticket.replace_following
        || ticket.linux_number != 3
        || !canonical_uuid(&ticket.linux_partuuid)
        || ticket.linux_virtual_begin != P105_LINUX_VIRTUAL_BEGIN
        || ticket.linux_virtual_end != P105_LINUX_VIRTUAL_END
        || ticket.linux_physical_begin != P105_LINUX_PHYSICAL_BEGIN
        || ticket.chunk_bytes != P105_CHUNK_BYTES
        || ticket.linux_bytes != P105_LINUX_BYTES
        || ticket.mapped_chunks != 265
    {
        return Err(refused(
            "the recovery ticket is not the P105 allocated Linux layout",
        ));
    }
    Ok(())
}

fn validate_install_layout(layout: &InstallLayoutBinding) -> Result<()> {
    for (digest, name) in [
        (&layout.plan_sha256, "Orchard Plan payload"),
        (&layout.image_sha256, "installed image"),
        (&layout.layer_sha256, "installed platform layer"),
        (&layout.hfs_plan_id, "install HFS plan"),
        (&layout.recovery_plan_id, "install recovery plan"),
        (&layout.ticket_sha256, "install recovery ticket"),
        (&layout.ticket_layout_sha256, "install ticket layout"),
        (&layout.before_header_sha256, "install preimage header"),
        (&layout.allocated_header_sha256, "install allocated header"),
        (
            &layout.volume_identity_sha256,
            "install HFS volume identity",
        ),
        (
            &layout.table.inspected_header_sha256,
            "inspected LwVM header",
        ),
        (&layout.table.planned_header_sha256, "planned LwVM header"),
    ] {
        require_sha(digest, name)?;
    }
    if layout.installed_evidence != "p105-autonomous-v1" || !layout.root_split {
        return Err(format_error(
            "the P105 install lacks its autonomous split evidence profile",
        ));
    }
    if layout.entry_id.is_empty()
        || layout.entry_id.len() > 64
        || !layout
            .entry_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(format_error("the P105 install entry ID is invalid"));
    }
    if layout.table.path != "/dev/applesftl0"
        || layout.table.kind != "lwvm"
        || layout.table.sector_bytes != P105_SECTOR_BYTES
        || layout.table.media_bytes != P105_MEDIA_BYTES
        || layout.table.chunk_bytes != P105_CHUNK_BYTES
        || layout.table.inspected_header_sha256 != layout.allocated_header_sha256
        || layout.table.inspected_entries != 3
        || layout.table.planned_entries != 4
    {
        return Err(format_error("the P105 install table identity is invalid"));
    }

    validate_install_partition(&layout.root, false)?;
    validate_install_partition(&layout.boot, true)?;
    let root_virtual_end = P105_LINUX_VIRTUAL_BEGIN
        .checked_add(P105_ROOT_BYTES)
        .ok_or_else(|| format_error("the P105 root virtual range overflows"))?;
    let root_chunks = P105_ROOT_BYTES.div_ceil(P105_CHUNK_BYTES);
    let boot_physical_begin = P105_LINUX_PHYSICAL_BEGIN
        .checked_add(root_chunks * P105_CHUNK_BYTES)
        .ok_or_else(|| format_error("the P105 boot physical range overflows"))?;
    if layout.root.number != 3
        || layout.root.name != "Linux"
        || layout.root.kind != LINUX_DATA_TYPE
        || layout.root.virtual_begin != P105_LINUX_VIRTUAL_BEGIN
        || layout.root.virtual_end != root_virtual_end
        || layout.root.physical_begin != P105_LINUX_PHYSICAL_BEGIN
        || layout.root.bytes != P105_ROOT_BYTES
        || layout.root.start_blocks != P105_LINUX_PHYSICAL_BEGIN / P105_SECTOR_BYTES
        || layout.root.blocks != P105_ROOT_BYTES / P105_SECTOR_BYTES
        || layout.root.attributes != 0
        || layout.root.create
        || layout.root.filesystem != "ext4"
        || layout.root.label.is_empty()
        || layout.root.label.len() > 16
        || !canonical_uuid(&layout.root.partuuid)
        || !canonical_uuid(&layout.root.filesystem_uuid)
    {
        return Err(format_error("the P105 root p3 binding is invalid"));
    }
    if layout.boot.number != 4
        || layout.boot.name != "Boot"
        || layout.boot.kind != XBOOTLDR_TYPE
        || layout.boot.virtual_begin != root_virtual_end
        || layout.boot.virtual_end != P105_LINUX_VIRTUAL_END
        || layout.boot.physical_begin != boot_physical_begin
        || layout.boot.bytes != P105_BOOT_BYTES
        || layout.boot.start_blocks != boot_physical_begin / P105_SECTOR_BYTES
        || layout.boot.blocks != P105_BOOT_BYTES / P105_SECTOR_BYTES
        || layout.boot.attributes != 0
        || !layout.boot.create
        || layout.boot.filesystem != "vfat"
        || !layout.boot.label.is_empty()
        || !canonical_uuid(&layout.boot.partuuid)
        || !canonical_fat_uuid(&layout.boot.filesystem_uuid)
        || layout.boot.partuuid == layout.root.partuuid
    {
        return Err(format_error("the P105 XBOOTLDR p4 binding is invalid"));
    }
    Ok(())
}

fn validate_install_partition(partition: &InstallPartitionBinding, boot: bool) -> Result<()> {
    if partition.virtual_begin >= partition.virtual_end
        || partition.bytes != partition.virtual_end - partition.virtual_begin
        || partition.start_blocks.checked_mul(P105_SECTOR_BYTES) != Some(partition.physical_begin)
        || partition.blocks.checked_mul(P105_SECTOR_BYTES) != Some(partition.bytes)
        || partition
            .physical_begin
            .checked_add(partition.bytes)
            .is_none()
    {
        return Err(format_error(if boot {
            "the P105 boot partition geometry is invalid"
        } else {
            "the P105 root partition geometry is invalid"
        }));
    }
    Ok(())
}

fn validate_install_links(
    layout: &InstallLayoutBinding,
    plan: &PlanBinding,
    ticket: &TicketBinding,
) -> Result<()> {
    if layout.hfs_plan_id != plan.plan_id
        || layout.hfs_plan_id != ticket.resize_plan_id
        || layout.recovery_plan_id != ticket.recovery_plan_id
        || layout.ticket_sha256 != ticket.ticket_sha256
        || layout.ticket_layout_sha256 != ticket.layout_sha256
        || layout.before_header_sha256 != ticket.before_header_sha256
        || layout.allocated_header_sha256 != ticket.allocated_header_sha256
        || layout.volume_identity_sha256 != ticket.volume_identity_sha256
        || layout.root.number != ticket.linux_number
        || layout.root.partuuid != ticket.linux_partuuid
        || layout.root.virtual_begin != ticket.linux_virtual_begin
        || layout.boot.virtual_end != ticket.linux_virtual_end
        || layout.root.physical_begin != ticket.linux_physical_begin
        || layout.table.chunk_bytes != ticket.chunk_bytes
        || layout.root.bytes.checked_add(layout.boot.bytes) != Some(ticket.linux_bytes)
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the P105 install layout differs from its allocated recovery ticket",
        ));
    }
    Ok(())
}

fn canonical_fat_uuid(value: &str) -> bool {
    value.len() == 8
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn validate_terminal(operation: Operation, terminal: &TerminalBinding) -> Result<()> {
    require_sha(&terminal.receipt_sha256, "terminal receipt")?;
    validate_identity(&terminal.identity, operation.requires_boot_identity())?;
    if let Some(entry) = &terminal.installed_entry {
        if operation != Operation::OrchardInstall || terminal.outcome != TerminalOutcome::Ok
            || entry.is_empty() || entry.len() > 256
            || !entry.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        {
            return Err(format_error("invalid BLS entry in the install terminal"));
        }
    }
    match (&terminal.mutation, operation.mutation()) {
        (Some(evidence), true) => {
            validate_driver_mutation(evidence)?;
            if terminal.outcome == TerminalOutcome::Ok
                && (evidence.mutation_count != 1
                    || evidence.intent_receipt_sha256.is_none()
                    || evidence.terminal_receipt_sha256.is_none())
            {
                return Err(format_error(
                    "a completed mutation lacks durable driver receipts",
                ));
            }
            Ok(())
        }
        (None, false) => Ok(()),
        _ => Err(format_error(
            "the terminal has the wrong mutation evidence shape",
        )),
    }
}

fn validate_driver_mutation(evidence: &DriverMutationEvidence) -> Result<()> {
    require_sha(&evidence.ledger_key, "mutation ledger key")?;
    require_optional_sha(&evidence.intent_receipt_sha256, "intent receipt")?;
    require_optional_sha(&evidence.terminal_receipt_sha256, "terminal receipt")?;
    match evidence.mutation_count {
        0 if evidence.intent_receipt_sha256.is_none()
            && evidence.terminal_receipt_sha256.is_none() =>
        {
            Ok(())
        }
        1 if evidence.intent_receipt_sha256.is_some() => Ok(()),
        _ => Err(format_error("the terminal mutation count is invalid")),
    }
}

fn validate_status_shape(
    operation: Operation,
    status: &MutationStatus,
    release: &ReleaseBinding,
) -> Result<()> {
    require_sha(&status.dispatch_intent_sha256, "status dispatch intent")?;
    require_sha(&status.observation_sha256, "status observation")?;
    require_sha(&status.receipt_sha256, "status receipt")?;
    require_sha(&status.ledger_key, "mutation ledger key")?;
    require_optional_sha(&status.intent_receipt_sha256, "intent receipt")?;
    require_optional_sha(&status.terminal_receipt_sha256, "terminal receipt")?;
    require_optional_sha(&status.local_intent_sha256, "local intent")?;
    let mut issues = status.issues.clone();
    issues.sort();
    issues.dedup();
    if issues != status.issues {
        return Err(format_error("the mutation status issues are not canonical"));
    }
    validate_status_evidence(
        status.state.into(),
        status.mutation_count,
        &status.intent_receipt_sha256,
        &status.terminal_receipt_sha256,
        &status.local_intent_sha256,
    )?;
    validate_status_release(
        operation,
        &status.orchard_recovery_revision,
        &status.storage_fence_sha256,
        release,
    )?;
    validate_status_updater(
        operation,
        status.state.into(),
        &status.update_request_sha256,
        &status.update_capabilities_sha256,
        &status.update_provider,
    )
}

fn validate_recorded_status(
    operation: Operation,
    status: &StatusBinding,
    expected_plan_id: &str,
    release: &ReleaseBinding,
) -> Result<()> {
    require_sha(&status.dispatch_intent_sha256, "resolved dispatch intent")?;
    require_sha(&status.plan_id, "resolved mutation plan ID")?;
    if status.plan_id != expected_plan_id {
        return Err(Error::new(
            Code::DeviceChanged,
            "the saved status names another mutation plan",
        ));
    }
    require_sha(&status.status_request_sha256, "status request")?;
    require_sha(
        &status.status_terminal_receipt_sha256,
        "status terminal receipt",
    )?;
    require_sha(&status.observation_sha256, "status observation")?;
    require_optional_sha(&status.intent_receipt_sha256, "intent receipt")?;
    require_optional_sha(&status.terminal_receipt_sha256, "terminal receipt")?;
    require_optional_sha(&status.local_intent_sha256, "local intent")?;
    require_sha(&status.ledger_key, "mutation ledger key")?;
    require_sha(&status.receipt_sha256, "status receipt")?;
    validate_status_evidence(
        status.state,
        status.mutation_count,
        &status.intent_receipt_sha256,
        &status.terminal_receipt_sha256,
        &status.local_intent_sha256,
    )?;
    validate_status_release(
        operation,
        &status.orchard_recovery_revision,
        &status.storage_fence_sha256,
        release,
    )?;
    validate_status_updater(
        operation,
        status.state,
        &status.update_request_sha256,
        &status.update_capabilities_sha256,
        &status.update_provider,
    )
}

fn validate_status_updater(
    operation: Operation,
    state: RecordedMutationState,
    request: &Option<String>,
    capabilities: &Option<String>,
    provider: &Option<UpdateProvider>,
) -> Result<()> {
    match operation {
        Operation::IosShrink
            if request.is_none() && capabilities.is_none() && provider.is_none() =>
        {
            Ok(())
        }
        Operation::LinuxApply => {
            require_optional_sha(request, "Linux update request")?;
            require_optional_sha(capabilities, "Linux update capabilities")?;
            let present = [
                request.is_some(),
                capabilities.is_some(),
                provider.is_some(),
            ];
            if present.iter().any(|value| *value) && present.iter().any(|value| !*value) {
                return Err(format_error(
                    "the Linux status has partial updater evidence",
                ));
            }
            if state != RecordedMutationState::InspectionRequired
                && present.iter().any(|value| !*value)
            {
                return Err(format_error(
                    "the definitive Linux status lacks updater evidence",
                ));
            }
            if let Some(provider) = provider {
                let valid_dev = provider.dev.split_once(':').is_some_and(|(major, minor)| {
                    !major.is_empty()
                        && !minor.is_empty()
                        && major.bytes().all(|byte| byte.is_ascii_digit())
                        && minor.bytes().all(|byte| byte.is_ascii_digit())
                });
                if provider.name != "applesftl0" || !valid_dev {
                    return Err(format_error(
                        "the Linux status names another update provider",
                    ));
                }
            }
            Ok(())
        }
        _ => Err(format_error(
            "the mutation status has the wrong updater evidence",
        )),
    }
}

fn validate_status_evidence(
    state: RecordedMutationState,
    mutation_count: u32,
    intent_receipt_sha256: &Option<String>,
    terminal_receipt_sha256: &Option<String>,
    local_intent_sha256: &Option<String>,
) -> Result<()> {
    match state {
        RecordedMutationState::NotStarted
            if mutation_count == 0
                && intent_receipt_sha256.is_none()
                && terminal_receipt_sha256.is_none()
                && local_intent_sha256.is_none() =>
        {
            Ok(())
        }
        RecordedMutationState::Completed
            if mutation_count == 1
                && intent_receipt_sha256.is_some()
                && terminal_receipt_sha256.is_some() =>
        {
            Ok(())
        }
        RecordedMutationState::InspectionRequired if mutation_count <= 1 => Ok(()),
        _ => Err(format_error("the mutation status evidence is inconsistent")),
    }
}

fn validate_status_release(
    operation: Operation,
    revision: &Option<String>,
    fence: &Option<String>,
    release: &ReleaseBinding,
) -> Result<()> {
    match operation {
        Operation::IosShrink if revision.is_none() && fence.is_none() => Ok(()),
        Operation::LinuxApply => {
            let revision = revision
                .as_deref()
                .ok_or_else(|| format_error("the Linux status lacks a recovery revision"))?;
            let fence = fence
                .as_deref()
                .ok_or_else(|| format_error("the Linux status lacks a storage fence"))?;
            require_revision(revision, "status recovery revision")?;
            require_sha(fence, "status storage fence")?;
            if revision != release.orchard_recovery_revision
                || fence != release.storage_fence_sha256
            {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the Linux status differs from the pinned recovery release",
                ));
            }
            Ok(())
        }
        _ => Err(format_error(
            "the mutation status has the wrong recovery evidence",
        )),
    }
}

fn validate_identity(identity: &IdentityBinding, boot_required: bool) -> Result<()> {
    require_sha(&identity.session_sha256, "session identity")?;
    if let Some(boot) = &identity.boot_sha256 {
        require_sha(boot, "boot identity")?;
    }
    if boot_required && identity.boot_sha256.is_none() {
        return Err(format_error("the recovery phase lacks a boot identity"));
    }
    Ok(())
}

fn encode(journal: &Journal) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(Stored {
        kind: KIND.into(),
        schema: SCHEMA,
        journal: journal.clone(),
        receipt_sha256: String::new(),
    })
    .map_err(|error| format_error(format!("cannot encode resize journal: {error}")))?;
    value
        .as_object_mut()
        .expect("stored journal object")
        .remove("receipt_sha256");
    let receipt = hex_digest(&canonical_bytes(&value)?);
    value
        .as_object_mut()
        .expect("stored journal object")
        .insert("receipt_sha256".into(), Value::String(receipt));
    canonical_bytes(&value)
}

fn decode(bytes: &[u8]) -> Result<Journal> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format_error(format!("the resize journal is invalid JSON: {error}")))?;
    if canonical_bytes(&value)?.as_slice() != bytes {
        return Err(format_error("the resize journal is not canonical JSON"));
    }
    let mut body = value
        .as_object()
        .cloned()
        .ok_or_else(|| format_error("the resize journal is not an object"))?;
    let receipt = body
        .remove("receipt_sha256")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| format_error("the resize journal has no receipt"))?;
    require_sha(&receipt, "journal receipt")?;
    if receipt != hex_digest(&canonical_bytes(&Value::Object(body))?) {
        return Err(format_error("the resize journal receipt is corrupt"));
    }
    let stored: Stored = serde_json::from_value(value)
        .map_err(|error| format_error(format!("the resize journal fields are invalid: {error}")))?;
    if stored.kind != KIND || stored.schema != SCHEMA {
        return Err(format_error(
            "the resize journal has another kind or schema",
        ));
    }
    validate_journal(&stored.journal)?;
    Ok(stored.journal)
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

fn journal_directory_state(directory: &Path) -> Result<JournalDirectoryState> {
    let mut lock = false;
    let mut journal = false;
    for entry in fs::read_dir(directory).context(directory.display())? {
        let entry = entry.context(directory.display())?;
        match entry.file_name().to_str() {
            Some(LOCK) if !lock => lock = true,
            Some(JOURNAL) if !journal => journal = true,
            _ => {
                return Err(format_error(
                    "the unpublished resize journal directory requires inspection",
                ))
            }
        }
    }
    match (lock, journal) {
        (false, false) => Ok(JournalDirectoryState::Empty),
        (true, false) => Ok(JournalDirectoryState::LockOnly),
        (true, true) => Ok(JournalDirectoryState::Published),
        (false, true) => Err(format_error(
            "the published resize journal has no durable lock",
        )),
    }
}

fn open_lock(directory: &Path, create: bool) -> Result<File> {
    let path = directory.join(LOCK);
    let file = if create {
        let file = create_private(&path)?;
        file.sync_all().context(path.display())?;
        sync_dir(directory)?;
        file
    } else {
        open_private(&path)?
    };
    lock_file(&path, file)
}

fn open_or_create_lock(directory: &Path) -> Result<File> {
    let path = directory.join(LOCK);
    let (file, created) = match create_private_io(&path) {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => (open_private(&path)?, false),
        Err(error) => return Err(Error::from(error).context(path.display())),
    };
    if created {
        set_mode(&path, 0o600)?;
        file.sync_all().context(path.display())?;
        sync_dir(directory)?;
    }
    lock_file(&path, file)
}

fn lock_file(path: &Path, file: File) -> Result<File> {
    validate_private_file(path, &file, 0)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(Error::new(
            Code::Locked,
            "another process holds the resize journal",
        )),
        Err(fs::TryLockError::Error(error)) => Err(Error::from(error).context(path.display())),
    }
}

fn create_private_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).context(path.display())
}

fn create_private(path: &Path) -> Result<File> {
    let file = create_private_io(path).context(path.display())?;
    set_mode(path, 0o600)?;
    Ok(file)
}

fn create_private_io(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    private_options(&mut options, 0o600);
    options.open(path)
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
        return Err(format_error("the resize journal directory is not private"));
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
        return Err(format_error("the resize journal file is not private"));
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = open_private(path)?;
    let length = file.metadata().context(path.display())?.len();
    if length == 0 || length > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the resize journal has an invalid size",
        ));
    }
    validate_private_file(path, &file, length)?;
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    if bytes.len() as u64 != length {
        return Err(format_error("the resize journal changed while it was read"));
    }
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

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).context(path.display())?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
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

fn require_plain(value: &str, min: usize, max: usize, name: &str) -> Result<()> {
    if !(min..=max).contains(&value.len())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b','))
    {
        return Err(format_error(format!("the resize {name} is invalid")));
    }
    Ok(())
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if value.len() != 64 || !lower_hex(value) {
        return Err(format_error(format!("the resize {name} digest is invalid")));
    }
    Ok(())
}

fn require_optional_sha(value: &Option<String>, name: &str) -> Result<()> {
    if let Some(value) = value {
        require_sha(value, name)?;
    }
    Ok(())
}

fn require_revision(value: &str, name: &str) -> Result<()> {
    if value.len() != 40 || !lower_hex(value) {
        return Err(format_error(format!("the resize {name} is invalid")));
    }
    Ok(())
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn canonical_ecid(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("0x") else {
        return false;
    };
    (8..=16).contains(&hex.len())
        && lower_hex(hex)
        && u64::from_str_radix(hex, 16).is_ok_and(|number| format!("0x{number:x}") == value)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const E: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    fn content(name: &str, sha256: &str) -> ContentReceipt {
        ContentReceipt {
            url: format!("https://example.invalid/{name}"),
            bytes: 4096,
            sha256: sha256.into(),
        }
    }

    fn member(path: &str, sha256: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1024,
            mode: if path.contains("launch")
                || path.ends_with("storage-fence")
                || path.ends_with("kloader")
            {
                0o755
            } else {
                0o644
            },
            sha256: sha256.into(),
        }
    }

    fn routes() -> RouteBinding {
        RouteBinding {
            native: NativeRouteBinding {
                name: "p105-resize-native".into(),
                provider: ProviderBinding {
                    repository: "example/native-provider".into(),
                    revision: "d".repeat(40),
                    index: content("native-index.json", A),
                    archive: content("native-provider.tar.gz", B),
                    manifest_sha256: C.into(),
                    materializer: MemberReceipt {
                        mode: 0o755,
                        ..member("bin/materialize-native", A)
                    },
                    recipe: member("recipe/p105-13G36.json", B),
                },
                launch_contract_sha256: D.into(),
                materialization: NativeMaterializationBinding {
                    request: MemberReceipt {
                        mode: 0o600,
                        ..member("native/materialize-request.json", A)
                    },
                    manifest: MemberReceipt {
                        mode: 0o600,
                        ..member("native/materialized/MANIFEST.json", B)
                    },
                    client_public: NativePublicKeyBinding {
                        algorithm: "ssh-ed25519".into(),
                        bytes: 108,
                        sha256: A.into(),
                        blob_sha256: E.into(),
                        comment: "orchard-p105-client-123456".into(),
                    },
                    host_public: NativePublicKeyBinding {
                        algorithm: "ssh-ed25519".into(),
                        bytes: 106,
                        sha256: B.into(),
                        blob_sha256: C.into(),
                        comment: "orchard-p105-host-123456".into(),
                    },
                },
                launcher: member("bin/launch-native", A),
                host_key: MemberReceipt {
                    bytes: 106,
                    ..member("etc/ssh/ssh_host_ed25519_key.pub", B)
                },
                inputs: NativeInputsBinding {
                    ios_kloader: member("inputs/kloader", A),
                    ibss_raw: member("inputs/iBSS.raw", B),
                    ibec_raw: MemberReceipt {
                        bytes: 282_624,
                        sha256: "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
                            .into(),
                        ..member("inputs/iBEC.raw", C)
                    },
                    ramdisk: MemberReceipt {
                        mode: 0o600,
                        ..member("inputs/ramdisk.dmg", D)
                    },
                    devicetree_img3: member("inputs/devicetree.img3", A),
                    kernelcache_img3: member("inputs/kernelcache.img3", B),
                    recovery_marker: member("inputs/recovery-marker", C),
                },
                boot_payload_sha256: D.into(),
            },
            linux: LinuxRouteBinding {
                name: "p105-resize-linux".into(),
                orchard_repository: "OrchardLinux/orchard".into(),
                orchard_revision: "c".repeat(40),
                index: content("orchard-index.toml", A),
                release: content("orchard-release.toml", B),
                platform_layer: content("platform-armv7.tar.gz", C),
                install_tools: content("install-tools.tar.gz", D),
                m1n1: content("m1n1-armv7.macho", A),
                m1n1_revision: "e".repeat(40),
                m1n1_source_key: E.into(),
                devicetree: member("boot/p105.dtb", B),
                storage_fence: member("install/storage-fence", A),
                authorized_keys: MemberReceipt {
                    path: "install/authorized_keys".into(),
                    bytes: 81,
                    mode: 0o600,
                    sha256: C.into(),
                },
                authorized_key_blob_sha256: E.into(),
                boot_payload_sha256: D.into(),
            },
        }
    }

    pub(super) fn binding() -> RunBinding {
        let mut binding = RunBinding {
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: TargetBinding {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                ecid: "0xaaaabbbbccc".into(),
                capacity_bytes: 64_000_000_000,
            },
            board_data: test_board_data_binding(),
            release: ReleaseBinding {
                index_sha256: A.into(),
                archive_sha256: B.into(),
                manifest_sha256: C.into(),
                source_revision: "a".repeat(40),
                driver_revision: "b".repeat(40),
                orchard_recovery_revision: "c".repeat(40),
                storage_fence_sha256: A.into(),
            },
            routes: routes(),
        };
        binding.routes.native.boot_payload_sha256 = native_boot_payload_sha256(&binding).unwrap();
        binding.routes.linux.boot_payload_sha256 = linux_boot_payload_sha256(&binding).unwrap();
        binding
    }

    fn plan() -> PlanBinding {
        PlanBinding {
            plan_id: B.into(),
            receipt_sha256: C.into(),
        }
    }

    fn ticket() -> TicketBinding {
        TicketBinding {
            ticket_sha256: A.into(),
            layout_sha256: B.into(),
            resize_plan_id: B.into(),
            recovery_plan_id: E.into(),
            before_header_sha256: C.into(),
            allocated_header_sha256: D.into(),
            volume_identity_sha256: E.into(),
            layout_class: "p105-allocated".into(),
            space: "linux".into(),
            created_linux: true,
            replace_following: false,
            linux_number: 3,
            linux_partuuid: "11111111-1111-4111-8111-111111111111".into(),
            linux_virtual_begin: P105_LINUX_VIRTUAL_BEGIN,
            linux_virtual_end: P105_LINUX_VIRTUAL_END,
            linux_physical_begin: P105_LINUX_PHYSICAL_BEGIN,
            chunk_bytes: P105_CHUNK_BYTES,
            linux_bytes: 17_752_043_520,
            mapped_chunks: 265,
        }
    }

    fn install_layout() -> InstallLayoutBinding {
        let root_virtual_end = P105_LINUX_VIRTUAL_BEGIN + P105_ROOT_BYTES;
        let boot_physical_begin = P105_LINUX_PHYSICAL_BEGIN
            + P105_ROOT_BYTES.div_ceil(P105_CHUNK_BYTES) * P105_CHUNK_BYTES;
        InstallLayoutBinding {
            installed_evidence: "p105-autonomous-v1".into(),
            plan_sha256: A.into(),
            entry_id: "omarchy-a".into(),
            image_sha256: B.into(),
            layer_sha256: C.into(),
            hfs_plan_id: B.into(),
            recovery_plan_id: E.into(),
            ticket_sha256: A.into(),
            ticket_layout_sha256: B.into(),
            before_header_sha256: C.into(),
            allocated_header_sha256: D.into(),
            volume_identity_sha256: E.into(),
            root_split: true,
            table: InstallTableBinding {
                path: "/dev/applesftl0".into(),
                kind: "lwvm".into(),
                sector_bytes: P105_SECTOR_BYTES,
                media_bytes: P105_MEDIA_BYTES,
                chunk_bytes: P105_CHUNK_BYTES,
                inspected_header_sha256: D.into(),
                planned_header_sha256: C.into(),
                inspected_entries: 3,
                planned_entries: 4,
            },
            root: InstallPartitionBinding {
                number: 3,
                name: "Linux".into(),
                kind: LINUX_DATA_TYPE.into(),
                partuuid: "11111111-1111-4111-8111-111111111111".into(),
                virtual_begin: P105_LINUX_VIRTUAL_BEGIN,
                virtual_end: root_virtual_end,
                physical_begin: P105_LINUX_PHYSICAL_BEGIN,
                bytes: P105_ROOT_BYTES,
                start_blocks: P105_LINUX_PHYSICAL_BEGIN / P105_SECTOR_BYTES,
                blocks: P105_ROOT_BYTES / P105_SECTOR_BYTES,
                attributes: 0,
                create: false,
                filesystem: "ext4".into(),
                filesystem_uuid: "22222222-2222-4222-8222-222222222222".into(),
                label: "omarchy-a".into(),
            },
            boot: InstallPartitionBinding {
                number: 4,
                name: "Boot".into(),
                kind: XBOOTLDR_TYPE.into(),
                partuuid: "33333333-3333-4333-8333-333333333333".into(),
                virtual_begin: root_virtual_end,
                virtual_end: P105_LINUX_VIRTUAL_END,
                physical_begin: boot_physical_begin,
                bytes: P105_BOOT_BYTES,
                start_blocks: boot_physical_begin / P105_SECTOR_BYTES,
                blocks: P105_BOOT_BYTES / P105_SECTOR_BYTES,
                attributes: 0,
                create: true,
                filesystem: "vfat".into(),
                filesystem_uuid: "A1B2C3D4".into(),
                label: String::new(),
            },
        }
    }

    fn identity(operation: Operation) -> IdentityBinding {
        IdentityBinding {
            boot_sha256: operation.requires_boot_identity().then(|| A.into()),
            session_sha256: B.into(),
        }
    }

    fn dispatch(operation: Operation) -> DispatchBinding {
        dispatch_with_intent(operation, C)
    }

    fn dispatch_with_intent(operation: Operation, intent: &str) -> DispatchBinding {
        DispatchBinding {
            request_sha256: A.into(),
            intent_sha256: operation.mutation().then(|| intent.into()),
            ledger_key: operation.mutation().then(|| {
                mutation_ledger_key(&binding(), operation, mutation_plan(operation)).unwrap()
            }),
            identity: identity(operation),
        }
    }

    fn terminal(operation: Operation, outcome: TerminalOutcome) -> TerminalBinding {
        TerminalBinding {
            installed_entry: None,
            receipt_sha256: C.into(),
            outcome,
            identity: identity(operation),
            mutation: operation.mutation().then(|| DriverMutationEvidence {
                mutation_count: 1,
                ledger_key: mutation_ledger_key(&binding(), operation, mutation_plan(operation))
                    .unwrap(),
                intent_receipt_sha256: Some(B.into()),
                terminal_receipt_sha256: Some(C.into()),
            }),
        }
    }

    fn mutation_plan(operation: Operation) -> &'static str {
        match operation {
            Operation::IosShrink => B,
            Operation::LinuxApply => E,
            _ => panic!("test operation has no mutation plan"),
        }
    }

    fn approve(store: &mut Store, operation: Operation) {
        store
            .approve(
                operation,
                ApprovalBinding {
                    request_sha256: A.into(),
                    receipt_sha256: B.into(),
                },
            )
            .unwrap();
    }

    fn complete(store: &mut Store, operation: Operation) {
        if operation.mutation() {
            approve(store, operation);
        }
        if operation == Operation::OrchardInstall {
            store.bind_install_layout(install_layout()).unwrap();
        }
        store.begin(operation, dispatch(operation)).unwrap();
        if operation == Operation::IosPlan {
            store.bind_plan(plan()).unwrap();
        }
        if operation == Operation::IosCollectTicket {
            store.bind_ticket(ticket()).unwrap();
        }
        store
            .finish(operation, terminal(operation, TerminalOutcome::Ok))
            .unwrap();
    }

    fn complete_until_install(store: &mut Store) {
        for operation in OPERATIONS[..8].iter().copied() {
            complete(store, operation);
        }
    }

    fn status(state: MutationState, operation: &str) -> MutationStatus {
        status_with_intent(state, operation, C)
    }

    fn status_with_intent(
        state: MutationState,
        operation: &str,
        dispatch_intent: &str,
    ) -> MutationStatus {
        let completed = state == MutationState::Completed;
        let mutation_count = u32::from(state != MutationState::NotStarted);
        let operation_kind = match operation {
            "ios-shrink" => Operation::IosShrink,
            "linux-apply" => Operation::LinuxApply,
            _ => panic!("unsupported test mutation"),
        };
        MutationStatus {
            operation: operation.into(),
            plan_id: mutation_plan(operation_kind).into(),
            dispatch_intent_sha256: dispatch_intent.into(),
            mutation_count,
            state,
            observation_sha256: A.into(),
            intent_receipt_sha256: completed.then(|| B.into()),
            terminal_receipt_sha256: completed.then(|| C.into()),
            local_intent_sha256: None,
            ledger_key: mutation_ledger_key(
                &binding(),
                operation_kind,
                mutation_plan(operation_kind),
            )
            .unwrap(),
            issues: Vec::new(),
            orchard_recovery_revision: (operation_kind == Operation::LinuxApply)
                .then(|| binding().release.orchard_recovery_revision),
            storage_fence_sha256: (operation_kind == Operation::LinuxApply)
                .then(|| binding().release.storage_fence_sha256),
            update_request_sha256: (operation_kind == Operation::LinuxApply).then(|| A.into()),
            update_capabilities_sha256: (operation_kind == Operation::LinuxApply).then(|| B.into()),
            update_provider: (operation_kind == Operation::LinuxApply).then(|| {
                super::super::protocol::UpdateProvider {
                    name: "applesftl0".into(),
                    dev: "8:0".into(),
                }
            }),
            receipt_sha256: C.into(),
        }
    }

    fn resolution() -> StatusResolutionBinding {
        StatusResolutionBinding {
            status_request_sha256: B.into(),
            status_terminal_receipt_sha256: C.into(),
        }
    }

    #[test]
    fn active_journal_cannot_issue_completed_run_receipt() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::create(&temporary.path().join("run"), binding()).unwrap();
        assert_eq!(
            store.completed_run_receipt().unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn completed_journal_issues_directory_bound_run_receipt() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        for operation in OPERATIONS {
            complete(&mut store, operation);
        }
        let receipt = store.completed_run_receipt().unwrap();
        assert_eq!(receipt.run_id, expected.run_id);
        assert_eq!(receipt.target, expected.target);
        assert_eq!(receipt.journal_directory, directory);
    }

    #[test]
    fn empty_and_lock_only_journal_directories_finish_initialization() {
        let temporary = tempfile::tempdir().unwrap();
        for name in ["empty", "lock-only"] {
            let directory = temporary.path().join(name);
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
            if name == "lock-only" {
                let lock = File::create(directory.join(LOCK)).unwrap();
                lock.set_permissions(fs::Permissions::from_mode(0o600))
                    .unwrap();
                lock.sync_all().unwrap();
            }
            let expected = binding();
            let store = Store::open_or_initialize(&directory, expected.clone()).unwrap();
            assert_eq!(store.journal().binding, expected);
            drop(store);
            let reopened = Store::open(&directory, &expected).unwrap();
            assert_eq!(reopened.journal().binding, expected);
            assert_eq!(reopened.journal().outcome, RunOutcome::Active);
            assert_eq!(reopened.current().unwrap().operation, Operation::IosPrepare);
        }
    }

    #[test]
    fn every_other_unpublished_journal_shape_requires_inspection() {
        let temporary = tempfile::tempdir().unwrap();
        for (name, member) in [("extra", "unexpected"), ("journal-only", JOURNAL)] {
            let directory = temporary.path().join(name);
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
            let file = File::create(directory.join(member)).unwrap();
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .unwrap();
            assert_eq!(
                Store::open_or_initialize(&directory, binding())
                    .unwrap_err()
                    .code,
                Code::Format
            );
        }
    }

    #[test]
    fn every_operation_boundary_survives_reopen() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        for (index, operation) in OPERATIONS.iter().copied().enumerate() {
            complete(&mut store, operation);
            drop(store);
            store = Store::open(&directory, &expected).unwrap();
            assert_eq!(
                store
                    .journal()
                    .phases
                    .iter()
                    .filter(|phase| phase.state == PhaseState::Completed)
                    .count(),
                index + 1
            );
            assert_eq!(
                store.journal().outcome,
                if index + 1 == OPERATIONS.len() {
                    RunOutcome::Completed
                } else {
                    RunOutcome::Active
                }
            );
        }
    }

    #[test]
    fn a_crash_at_each_dispatch_boundary_has_one_safe_resume_state() {
        for (index, operation) in OPERATIONS.iter().copied().enumerate() {
            let temporary = tempfile::tempdir().unwrap();
            let directory = temporary.path().join("run");
            let expected = binding();
            let mut store = Store::create(&directory, expected.clone()).unwrap();
            for prior in OPERATIONS[..index].iter().copied() {
                complete(&mut store, prior);
            }
            if operation.mutation() {
                approve(&mut store, operation);
            }
            if operation == Operation::OrchardInstall {
                store.bind_install_layout(install_layout()).unwrap();
            }
            store.begin(operation, dispatch(operation)).unwrap();
            drop(store);

            let mut reopened = Store::open(&directory, &expected).unwrap();
            if operation.mutation() {
                assert_eq!(reopened.journal().outcome, RunOutcome::InspectionRequired);
                assert_eq!(
                    reopened.current().unwrap().state,
                    PhaseState::InspectionRequired
                );
                reopened
                    .resolve_mutation(
                        &status(MutationState::NotStarted, operation.as_str()),
                        resolution(),
                    )
                    .unwrap();
                assert_eq!(reopened.current().unwrap().state, PhaseState::Pending);
                assert!(reopened.current().unwrap().approval.is_none());
            } else {
                assert_eq!(reopened.journal().outcome, RunOutcome::Active);
                assert_eq!(reopened.current().unwrap().state, PhaseState::Pending);
                assert_eq!(reopened.current().unwrap().attempts.len(), 1);
            }
        }
    }

    #[test]
    fn interrupted_mutation_requires_status_and_a_new_approval() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);

        let mut store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
        assert_eq!(
            store.current().unwrap().state,
            PhaseState::InspectionRequired
        );
        assert!(store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .is_err());
        store
            .resolve_mutation(
                &status(MutationState::NotStarted, "ios-shrink"),
                resolution(),
            )
            .unwrap();
        assert_eq!(store.current().unwrap().state, PhaseState::Pending);
        assert!(store.current().unwrap().approval.is_none());
        assert!(store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .is_err());
        approve(&mut store, Operation::IosShrink);
        store
            .begin(
                Operation::IosShrink,
                dispatch_with_intent(Operation::IosShrink, D),
            )
            .unwrap();
        store
            .finish(
                Operation::IosShrink,
                terminal(Operation::IosShrink, TerminalOutcome::Ok),
            )
            .unwrap();
    }

    #[test]
    fn completed_mutation_status_advances_without_redispatch() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        store
            .resolve_mutation(
                &status(MutationState::Completed, "ios-shrink"),
                resolution(),
            )
            .unwrap();
        assert_eq!(
            store.current().unwrap().operation,
            Operation::IosCollectTicket
        );
        assert_eq!(store.journal().phases[2].attempts.len(), 1);
    }

    #[test]
    fn inspection_status_never_reopens_the_dispatch_gate() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        store
            .resolve_mutation(
                &status(MutationState::InspectionRequired, "ios-shrink"),
                resolution(),
            )
            .unwrap();
        drop(store);
        let store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
    }

    #[test]
    fn status_is_bound_to_the_current_unique_dispatch_intent() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        store
            .resolve_mutation(
                &status(MutationState::NotStarted, "ios-shrink"),
                resolution(),
            )
            .unwrap();
        approve(&mut store, Operation::IosShrink);
        store
            .begin(
                Operation::IosShrink,
                dispatch_with_intent(Operation::IosShrink, D),
            )
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        assert!(store
            .resolve_mutation(
                &status(MutationState::NotStarted, "ios-shrink"),
                resolution(),
            )
            .is_err());
        store
            .resolve_mutation(
                &status_with_intent(MutationState::NotStarted, "ios-shrink", D),
                resolution(),
            )
            .unwrap();
    }

    #[test]
    fn one_attempt_accepts_only_one_status_resolution() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        let blocked = status(MutationState::InspectionRequired, "ios-shrink");
        store.resolve_mutation(&blocked, resolution()).unwrap();
        assert!(store.resolve_mutation(&blocked, resolution()).is_err());
    }

    #[test]
    fn status_must_match_retained_driver_ledger_evidence() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let mut store = Store::create(&directory, binding()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        store
            .finish(
                Operation::IosShrink,
                terminal(Operation::IosShrink, TerminalOutcome::BlockedInspection),
            )
            .unwrap();
        let mut incomplete = status(MutationState::InspectionRequired, "ios-shrink");
        assert!(store.resolve_mutation(&incomplete, resolution()).is_err());
        incomplete.intent_receipt_sha256 = Some(B.into());
        incomplete.terminal_receipt_sha256 = Some(C.into());
        store.resolve_mutation(&incomplete, resolution()).unwrap();
        let evidence = store.journal().phases[2].attempts[0]
            .terminal
            .as_ref()
            .unwrap()
            .mutation
            .as_ref()
            .unwrap();
        assert_eq!(evidence.mutation_count, 1);
        assert_eq!(
            evidence.ledger_key,
            mutation_ledger_key(&binding(), Operation::IosShrink, B).unwrap()
        );
        assert_eq!(evidence.intent_receipt_sha256.as_deref(), Some(B));
        assert_eq!(evidence.terminal_receipt_sha256.as_deref(), Some(C));
    }

    #[test]
    fn interrupted_read_only_attempt_is_retained_and_can_run_again() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        store
            .begin(Operation::IosPrepare, dispatch(Operation::IosPrepare))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.current().unwrap().state, PhaseState::Pending);
        assert_eq!(store.current().unwrap().attempts.len(), 1);
        store
            .begin(Operation::IosPrepare, dispatch(Operation::IosPrepare))
            .unwrap();
        assert_eq!(store.current().unwrap().attempts.len(), 2);
    }

    #[test]
    fn plan_approval_and_phase_order_are_exact() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let mut store = Store::create(&directory, binding()).unwrap();
        assert!(store
            .begin(Operation::IosPlan, dispatch(Operation::IosPlan))
            .is_err());
        complete(&mut store, Operation::IosPrepare);
        store
            .begin(Operation::IosPlan, dispatch(Operation::IosPlan))
            .unwrap();
        assert!(store
            .finish(
                Operation::IosPlan,
                terminal(Operation::IosPlan, TerminalOutcome::Ok),
            )
            .is_err());
        store.bind_plan(plan()).unwrap();
        store
            .finish(
                Operation::IosPlan,
                terminal(Operation::IosPlan, TerminalOutcome::Ok),
            )
            .unwrap();
        approve(&mut store, Operation::IosShrink);
        let mut wrong = dispatch(Operation::IosShrink);
        wrong.request_sha256 = B.into();
        assert!(store.begin(Operation::IosShrink, wrong).is_err());
    }

    #[test]
    fn needs_action_keeps_the_phase_current_with_bounded_attempts() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let mut store = Store::create(&directory, binding()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        complete(&mut store, Operation::IosShrink);
        store
            .begin(
                Operation::IosCollectTicket,
                dispatch(Operation::IosCollectTicket),
            )
            .unwrap();
        store
            .finish(
                Operation::IosCollectTicket,
                terminal(Operation::IosCollectTicket, TerminalOutcome::NeedsAction),
            )
            .unwrap();
        assert_eq!(store.current().unwrap().state, PhaseState::NeedsAction);
        store
            .begin(
                Operation::IosCollectTicket,
                dispatch(Operation::IosCollectTicket),
            )
            .unwrap();
    }

    #[test]
    fn released_space_ticket_never_reaches_table_mutation() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let mut store = Store::create(&directory, binding()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        complete(&mut store, Operation::IosShrink);
        store
            .begin(
                Operation::IosCollectTicket,
                dispatch(Operation::IosCollectTicket),
            )
            .unwrap();
        let mut released = ticket();
        released.layout_class = "p105-released".into();
        released.space = "free".into();
        released.created_linux = false;
        assert!(store.bind_ticket(released).is_err());
        let mut short_map = ticket();
        short_map.mapped_chunks = 264;
        assert!(store.bind_ticket(short_map).is_err());
        let mut changed_bytes = ticket();
        changed_bytes.linux_bytes -= 4096;
        assert!(store.bind_ticket(changed_bytes).is_err());
        assert!(store
            .finish(
                Operation::IosCollectTicket,
                terminal(Operation::IosCollectTicket, TerminalOutcome::Ok),
            )
            .is_err());
        store.bind_ticket(ticket()).unwrap();
        store
            .finish(
                Operation::IosCollectTicket,
                terminal(Operation::IosCollectTicket, TerminalOutcome::Ok),
            )
            .unwrap();
        complete(&mut store, Operation::NativeProve);
        complete(&mut store, Operation::LinuxPreflight);
        approve(&mut store, Operation::LinuxApply);
        assert!(store
            .begin(Operation::LinuxApply, dispatch(Operation::LinuxApply))
            .is_ok());
    }

    #[test]
    fn orchard_install_requires_and_reopens_the_exact_layout() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete_until_install(&mut store);
        assert!(store
            .begin(
                Operation::OrchardInstall,
                dispatch(Operation::OrchardInstall)
            )
            .is_err());
        store.bind_install_layout(install_layout()).unwrap();
        store.bind_install_layout(install_layout()).unwrap();
        let mut wrong = dispatch(Operation::OrchardInstall);
        wrong.request_sha256 = D.into();
        assert_eq!(
            store
                .begin(Operation::OrchardInstall, wrong)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        drop(store);

        let mut store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.journal().install_layout, Some(install_layout()));
        store
            .begin(
                Operation::OrchardInstall,
                dispatch(Operation::OrchardInstall),
            )
            .unwrap();
        drop(store);

        let mut store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.current().unwrap().state, PhaseState::Pending);
        assert_eq!(store.current().unwrap().attempts.len(), 1);
        store.bind_install_layout(install_layout()).unwrap();
        store
            .begin(
                Operation::OrchardInstall,
                dispatch(Operation::OrchardInstall),
            )
            .unwrap();
        assert_eq!(store.current().unwrap().attempts.len(), 2);
    }

    #[test]
    fn install_layout_reopen_rejects_tamper_swap_and_missing_fields() {
        fn bound(path: &Path, expected: &RunBinding) {
            let mut store = Store::create(path, expected.clone()).unwrap();
            complete_until_install(&mut store);
            store.bind_install_layout(install_layout()).unwrap();
        }

        let temporary = tempfile::tempdir().unwrap();
        let expected = binding();

        let geometry = temporary.path().join("geometry");
        bound(&geometry, &expected);
        rewrite_outer_receipt(&geometry.join(JOURNAL), |value| {
            value["journal"]["install_layout"]["root"]["blocks"] =
                json!(P105_ROOT_BYTES / P105_SECTOR_BYTES - 1);
        });
        assert!(Store::open(&geometry, &expected).is_err());

        let swapped = temporary.path().join("swapped");
        bound(&swapped, &expected);
        rewrite_outer_receipt(&swapped.join(JOURNAL), |value| {
            value["journal"]["install_layout"]["root"]["partuuid"] =
                Value::String("55555555-5555-4555-8555-555555555555".into());
        });
        assert!(Store::open(&swapped, &expected).is_err());

        let plan = temporary.path().join("plan");
        bound(&plan, &expected);
        rewrite_outer_receipt(&plan.join(JOURNAL), |value| {
            value["journal"]["install_layout"]["hfs_plan_id"] = Value::String(D.into());
        });
        assert!(Store::open(&plan, &expected).is_err());

        let missing = temporary.path().join("missing");
        bound(&missing, &expected);
        rewrite_outer_receipt(&missing.join(JOURNAL), |value| {
            value["journal"]["install_layout"]["boot"]
                .as_object_mut()
                .unwrap()
                .remove("partuuid");
        });
        assert!(Store::open(&missing, &expected).is_err());
    }

    #[test]
    fn canonical_receipt_tamper_and_wrong_binding_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let store = Store::create(&directory, expected.clone()).unwrap();
        drop(store);
        let path = directory.join(JOURNAL);
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.ends_with(b"\n"));
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(canonical_bytes(&value).unwrap(), bytes);

        let mut other = expected.clone();
        other.target.ecid = "0xaaaabbbbccd".into();
        other.routes.native.boot_payload_sha256 = native_boot_payload_sha256(&other).unwrap();
        other.routes.linux.boot_payload_sha256 = linux_boot_payload_sha256(&other).unwrap();
        assert_eq!(
            Store::open(&directory, &other).unwrap_err().code,
            Code::DeviceChanged
        );

        let mut other = expected.clone();
        other.board_data.inventory_sha256 = "8".repeat(64);
        other.board_data.source = BoardDataSourceBinding::Explicit {
            inventory_sha256: "8".repeat(64),
        };
        assert_eq!(
            Store::open(&directory, &other).unwrap_err().code,
            Code::DeviceChanged
        );

        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["journal"]["binding"]["target"]["ecid"] = Value::String("0xaaaabbbbccd".into());
        fs::write(&path, canonical_bytes(&value).unwrap()).unwrap();
        assert!(Store::open(&directory, &expected).is_err());
    }

    #[test]
    fn linked_and_permissive_files_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let store = Store::create(&directory, expected.clone()).unwrap();
        drop(store);
        let journal = directory.join(JOURNAL);
        let linked = temporary.path().join("linked");
        fs::hard_link(&journal, &linked).unwrap();
        assert!(Store::open(&directory, &expected).is_err());
        fs::remove_file(&linked).unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Store::open(&directory, &expected).is_err());
    }

    #[test]
    fn recovery_and_install_terminals_require_boot_identity() {
        let mut missing_boot = terminal(Operation::NativeProve, TerminalOutcome::Ok);
        missing_boot.identity.boot_sha256 = None;
        assert!(validate_terminal(Operation::NativeProve, &missing_boot).is_err());
        assert!(validate_terminal(
            Operation::IosPrepare,
            &terminal(Operation::IosPrepare, TerminalOutcome::Ok)
        )
        .is_ok());
    }

    #[test]
    fn every_dispatch_has_a_session_and_recovery_dispatches_have_a_boot() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let mut store = Store::create(&directory, binding()).unwrap();
        let mut missing_session = dispatch(Operation::IosPrepare);
        missing_session.identity.session_sha256.clear();
        assert!(store.begin(Operation::IosPrepare, missing_session).is_err());

        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        complete(&mut store, Operation::IosShrink);
        complete(&mut store, Operation::IosCollectTicket);
        let mut missing_boot = dispatch(Operation::NativeProve);
        missing_boot.identity.boot_sha256 = None;
        assert!(store.begin(Operation::NativeProve, missing_boot).is_err());
        store
            .begin(Operation::NativeProve, dispatch(Operation::NativeProve))
            .unwrap();
        let mut wrong_boot = terminal(Operation::NativeProve, TerminalOutcome::Ok);
        wrong_boot.identity.boot_sha256 = Some(D.into());
        assert_eq!(
            store
                .finish(Operation::NativeProve, wrong_boot)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn persistence_failure_at_begin_poisons_the_live_handle() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(store
            .begin(Operation::IosPrepare, dispatch(Operation::IosPrepare))
            .is_err());
        assert!(store
            .begin(Operation::IosPrepare, dispatch(Operation::IosPrepare))
            .is_err());
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        drop(store);
        let store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.current().unwrap().state, PhaseState::Pending);
        assert!(store.current().unwrap().attempts.is_empty());
    }

    #[test]
    fn persistence_failure_after_mutation_terminal_reopens_for_inspection() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(store
            .finish(
                Operation::IosShrink,
                terminal(Operation::IosShrink, TerminalOutcome::Ok),
            )
            .is_err());
        assert!(store
            .finish(
                Operation::IosShrink,
                terminal(Operation::IosShrink, TerminalOutcome::Ok),
            )
            .is_err());
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        drop(store);
        let store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
        assert_eq!(
            store.current().unwrap().state,
            PhaseState::InspectionRequired
        );
    }

    #[test]
    fn mutation_ledger_keys_match_python_driver_vectors() {
        assert_eq!(
            mutation_ledger_key(&binding(), Operation::IosShrink, B).unwrap(),
            "799c0ac4cebd46cef612d1e2438e9b7d84e3701a7bf22b9cc0684c0f6d87f92f"
        );
        assert_eq!(
            mutation_ledger_key(&binding(), Operation::LinuxApply, E).unwrap(),
            "c6977f4ed160191a449db147c11b718d392279000296a2a9763ea78cf8fda8cd"
        );
    }

    #[test]
    fn successful_mutation_terminal_requires_one_mutation_and_both_receipts() {
        let mut zero = terminal(Operation::IosShrink, TerminalOutcome::Ok);
        zero.mutation = Some(DriverMutationEvidence {
            mutation_count: 0,
            ledger_key: mutation_ledger_key(&binding(), Operation::IosShrink, B).unwrap(),
            intent_receipt_sha256: None,
            terminal_receipt_sha256: None,
        });
        assert!(validate_terminal(Operation::IosShrink, &zero).is_err());

        let mut missing_terminal = terminal(Operation::IosShrink, TerminalOutcome::Ok);
        missing_terminal
            .mutation
            .as_mut()
            .unwrap()
            .terminal_receipt_sha256 = None;
        assert!(validate_terminal(Operation::IosShrink, &missing_terminal).is_err());
    }

    #[test]
    fn linux_status_count_and_release_pins_are_exact() {
        let release = binding().release;
        let complete = status_with_intent(MutationState::Completed, "linux-apply", C);
        assert!(validate_status_shape(Operation::LinuxApply, &complete, &release).is_ok());

        let mut zero = complete.clone();
        zero.mutation_count = 0;
        assert!(validate_status_shape(Operation::LinuxApply, &zero, &release).is_err());

        let mut other_fence = complete;
        other_fence.storage_fence_sha256 = Some(D.into());
        assert!(validate_status_shape(Operation::LinuxApply, &other_fence, &release).is_err());

        let mut partial = status_with_intent(MutationState::InspectionRequired, "linux-apply", C);
        partial.update_provider = None;
        assert!(validate_status_shape(Operation::LinuxApply, &partial, &release).is_err());

        partial.update_request_sha256 = None;
        partial.update_capabilities_sha256 = None;
        assert!(validate_status_shape(Operation::LinuxApply, &partial, &release).is_ok());
    }

    #[test]
    fn linux_mutation_rejects_hfs_plan_and_swapped_ticket_identities() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        complete(&mut store, Operation::IosShrink);
        store
            .begin(
                Operation::IosCollectTicket,
                dispatch(Operation::IosCollectTicket),
            )
            .unwrap();
        store.bind_ticket(ticket()).unwrap();
        let mut swapped = ticket();
        swapped.recovery_plan_id = D.into();
        assert!(store.bind_ticket(swapped).is_err());
        store
            .finish(
                Operation::IosCollectTicket,
                terminal(Operation::IosCollectTicket, TerminalOutcome::Ok),
            )
            .unwrap();
        complete(&mut store, Operation::NativeProve);
        complete(&mut store, Operation::LinuxPreflight);
        approve(&mut store, Operation::LinuxApply);

        let mut wrong_ledger = dispatch(Operation::LinuxApply);
        wrong_ledger.ledger_key =
            Some(mutation_ledger_key(&binding(), Operation::LinuxApply, B).unwrap());
        assert!(store.begin(Operation::LinuxApply, wrong_ledger).is_err());
        store
            .begin(Operation::LinuxApply, dispatch(Operation::LinuxApply))
            .unwrap();
        drop(store);

        let mut store = Store::open(&directory, &expected).unwrap();
        let mut wrong_status = status(MutationState::NotStarted, "linux-apply");
        wrong_status.plan_id = B.into();
        assert!(store.resolve_mutation(&wrong_status, resolution()).is_err());
        store
            .resolve_mutation(
                &status(MutationState::NotStarted, "linux-apply"),
                resolution(),
            )
            .unwrap();
        let saved = store.journal().phases[6].attempts[0]
            .status
            .as_ref()
            .unwrap();
        assert_eq!(saved.update_request_sha256.as_deref(), Some(A));
        assert_eq!(saved.update_capabilities_sha256.as_deref(), Some(B));
        assert_eq!(saved.update_provider.as_ref().unwrap().name, "applesftl0");
        drop(store);

        let reopened = Store::open(&directory, &expected).unwrap();
        assert_eq!(
            reopened.journal().phases[6].attempts[0]
                .status
                .as_ref()
                .unwrap()
                .update_provider
                .as_ref()
                .unwrap()
                .dev,
            "8:0"
        );
        drop(reopened);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][6]["attempts"][0]["status"]["update_provider"]["name"] =
                Value::String("another-device".into());
        });
        assert!(Store::open(&directory, &expected).is_err());
    }

    #[test]
    fn linux_mutation_requires_latest_preflight_identity_and_can_repeat_preflight() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        for operation in OPERATIONS[..6].iter().copied() {
            complete(&mut store, operation);
        }
        approve(&mut store, Operation::LinuxApply);

        let mut changed_apply = dispatch(Operation::LinuxApply);
        changed_apply.identity.boot_sha256 = Some(D.into());
        changed_apply.identity.session_sha256 = C.into();
        assert_eq!(
            store
                .begin(Operation::LinuxApply, changed_apply.clone())
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );

        let mut changed_preflight = dispatch(Operation::LinuxPreflight);
        changed_preflight.identity = changed_apply.identity.clone();
        store
            .repeat_linux_preflight(changed_preflight.clone())
            .unwrap();
        assert_eq!(
            store.current().unwrap().operation,
            Operation::LinuxPreflight
        );
        assert!(store.journal().phases[6].approval.is_none());
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.current().unwrap().state, PhaseState::Pending);
        store
            .begin(Operation::LinuxPreflight, changed_preflight.clone())
            .unwrap();
        let mut completed = terminal(Operation::LinuxPreflight, TerminalOutcome::Ok);
        completed.identity = changed_preflight.identity;
        store.finish(Operation::LinuxPreflight, completed).unwrap();

        approve(&mut store, Operation::LinuxApply);
        store.begin(Operation::LinuxApply, changed_apply).unwrap();
        drop(store);
        let store = Store::open(&directory, &expected).unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
        assert_eq!(
            store.current().unwrap().state,
            PhaseState::InspectionRequired
        );
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][6]["attempts"][0]["dispatch"]["identity"]
                ["session_sha256"] = Value::String(B.into());
        });
        assert!(Store::open(&directory, &expected).is_err());
    }

    #[test]
    fn route_provenance_is_immutable_and_release_bound() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();

        let mut role_swapped = binding();
        let ibss = role_swapped.routes.native.inputs.ibss_raw.clone();
        role_swapped.routes.native.inputs.ibss_raw =
            role_swapped.routes.native.inputs.ibec_raw.clone();
        role_swapped.routes.native.inputs.ibec_raw = ibss;
        assert!(Store::create(&temporary.path().join("role-swap"), role_swapped).is_err());

        let store = Store::create(&directory, expected.clone()).unwrap();
        drop(store);

        let mut swapped = expected.clone();
        let ibss = swapped.routes.native.inputs.ibss_raw.clone();
        swapped.routes.native.inputs.ibss_raw = swapped.routes.native.inputs.ibec_raw.clone();
        swapped.routes.native.inputs.ibec_raw = ibss;
        assert_eq!(
            Store::open(&directory, &swapped).unwrap_err().code,
            Code::Format
        );
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            let ibss =
                value["journal"]["binding"]["routes"]["native"]["inputs"]["ibss_raw"].clone();
            value["journal"]["binding"]["routes"]["native"]["inputs"]["ibss_raw"] =
                value["journal"]["binding"]["routes"]["native"]["inputs"]["ibec_raw"].clone();
            value["journal"]["binding"]["routes"]["native"]["inputs"]["ibec_raw"] = ibss;
        });
        assert_eq!(
            Store::open(&directory, &expected).unwrap_err().code,
            Code::Format
        );

        let revision_directory = temporary.path().join("m1n1-route-swap");
        let store = Store::create(&revision_directory, expected.clone()).unwrap();
        drop(store);
        let mut another_m1n1 = expected.clone();
        another_m1n1.routes.linux.m1n1_revision = "d".repeat(40);
        another_m1n1.routes.linux.boot_payload_sha256 =
            linux_boot_payload_sha256(&another_m1n1).unwrap();
        assert_eq!(
            Store::open(&revision_directory, &another_m1n1)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        rewrite_outer_receipt(&revision_directory.join(JOURNAL), |value| {
            value["journal"]["binding"]["routes"]["linux"]["m1n1_revision"] =
                Value::String("d".repeat(40));
        });
        assert_eq!(
            Store::open(&revision_directory, &expected)
                .unwrap_err()
                .code,
            Code::Format
        );

        let mut wrong_revision = binding();
        wrong_revision.routes.linux.orchard_revision = "d".repeat(40);
        assert!(Store::create(&temporary.path().join("revision"), wrong_revision).is_err());

        let mut wrong_fence = binding();
        wrong_fence.routes.linux.storage_fence.sha256 = D.into();
        assert!(Store::create(&temporary.path().join("fence"), wrong_fence).is_err());

        let mut unsafe_mode = binding();
        unsafe_mode.routes.native.launcher.mode = 0o4755;
        assert!(Store::create(&temporary.path().join("mode"), unsafe_mode).is_err());

        let mut wrong_name = binding();
        wrong_name.routes.native.name = "p105-native-recovery".into();
        assert!(Store::create(&temporary.path().join("native-name"), wrong_name).is_err());

        let mut wrong_name = binding();
        wrong_name.routes.linux.name = "p105-linux-recovery".into();
        assert!(Store::create(&temporary.path().join("linux-name"), wrong_name).is_err());

        let mut wrong_repository = binding();
        wrong_repository.routes.linux.orchard_repository = "example/orchard".into();
        assert!(Store::create(&temporary.path().join("repository"), wrong_repository).is_err());

        let mut wrong_kloader_mode = binding();
        wrong_kloader_mode.routes.native.inputs.ios_kloader.mode = 0o644;
        assert!(
            Store::create(&temporary.path().join("kloader-mode"), wrong_kloader_mode,).is_err()
        );

        let mut wrong_ramdisk_mode = binding();
        wrong_ramdisk_mode.routes.native.inputs.ramdisk.mode = 0o644;
        assert!(Store::create(&temporary.path().join("ramdisk-mode"), wrong_ramdisk_mode).is_err());

        let mut wrong_fence_mode = binding();
        wrong_fence_mode.routes.linux.storage_fence.mode = 0o644;
        assert!(Store::create(&temporary.path().join("fence-mode"), wrong_fence_mode).is_err());

        let mut wrong_key_mode = binding();
        wrong_key_mode.routes.linux.authorized_keys.mode = 0o644;
        assert!(Store::create(&temporary.path().join("key-mode"), wrong_key_mode).is_err());

        let mut wrong_key_path = binding();
        wrong_key_path.routes.linux.authorized_keys.path = "etc/orchard/authorized_keys".into();
        assert!(Store::create(&temporary.path().join("key-path"), wrong_key_path).is_err());

        let mut wrong_fence_path = binding();
        wrong_fence_path.routes.linux.storage_fence.path = "storage-fence".into();
        assert!(Store::create(&temporary.path().join("fence-path"), wrong_fence_path).is_err());

        let mut absolute_dtb_path = binding();
        absolute_dtb_path.routes.linux.devicetree.path = "/boot/p105.dtb".into();
        assert!(Store::create(&temporary.path().join("absolute-dtb"), absolute_dtb_path).is_err());

        let mut missing_provider = binding();
        missing_provider.routes.native.provider.repository.clear();
        assert!(Store::create(&temporary.path().join("provider"), missing_provider).is_err());

        let mut missing_m1n1_source = binding();
        missing_m1n1_source.routes.linux.m1n1_source_key.clear();
        assert!(
            Store::create(&temporary.path().join("m1n1-source"), missing_m1n1_source,).is_err()
        );

        let mut missing_m1n1_revision = binding();
        missing_m1n1_revision.routes.linux.m1n1_revision.clear();
        assert!(Store::create(
            &temporary.path().join("m1n1-revision"),
            missing_m1n1_revision,
        )
        .is_err());

        let mut missing_board_data = binding();
        missing_board_data.board_data.file_count = 0;
        assert!(Store::create(
            &temporary.path().join("board-data-count"),
            missing_board_data,
        )
        .is_err());

        let mut mismatched_board_data = binding();
        mismatched_board_data.board_data.source = BoardDataSourceBinding::Explicit {
            inventory_sha256: E.into(),
        };
        assert!(Store::create(
            &temporary.path().join("board-data-source"),
            mismatched_board_data,
        )
        .is_err());
    }

    #[test]
    fn linux_route_digest_helper_matches_the_run_wrapper_and_binds_route_fields() {
        let complete = binding();
        let direct =
            linux_route_boot_payload_sha256(&complete.target, &complete.routes.linux).unwrap();
        assert_eq!(direct, linux_boot_payload_sha256(&complete).unwrap());

        let mut route = complete.routes.linux.clone();
        route.install_tools.sha256 = E.into();
        assert_ne!(
            direct,
            linux_route_boot_payload_sha256(&complete.target, &route).unwrap()
        );

        let mut route = complete.routes.linux.clone();
        route.authorized_keys.sha256 = E.into();
        assert_ne!(
            direct,
            linux_route_boot_payload_sha256(&complete.target, &route).unwrap()
        );

        let mut target = complete.target.clone();
        target.ecid = "0x1".into();
        assert_ne!(
            direct,
            linux_route_boot_payload_sha256(&target, &complete.routes.linux).unwrap()
        );

        let mut route = complete.routes.linux.clone();
        route.boot_payload_sha256 = D.into();
        assert_eq!(
            direct,
            linux_route_boot_payload_sha256(&complete.target, &route).unwrap()
        );
    }

    #[test]
    fn native_materialization_receipts_are_exact_and_immutable() {
        let temporary = tempfile::tempdir().unwrap();
        let expected = binding();
        assert_eq!(
            expected.routes.native.boot_payload_sha256,
            "8c3e390dfb1a3781ca7cfab8d99b0c7f9548cae1a1c05909b2a49cad21fb6d75"
        );
        assert_eq!(
            expected.routes.linux.boot_payload_sha256,
            "65269fcb601bc84ec0467c757f9cf189d579e7f59deed5612ecef69d7c3c4289"
        );

        let mut invalid = binding();
        invalid.run_id = "12345678-1234-4234-8234-123456789ABC".into();
        assert!(Store::create(&temporary.path().join("run-id"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.launch_contract_sha256 = C.into();
        assert!(Store::create(&temporary.path().join("launch-contract"), invalid).is_err());

        let mut invalid = binding();
        invalid.target.capacity_bytes -= 1;
        invalid.routes.native.boot_payload_sha256 = native_boot_payload_sha256(&invalid).unwrap();
        assert!(Store::create(&temporary.path().join("target-capacity"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.provider.materializer.mode = 0o644;
        assert!(Store::create(&temporary.path().join("materializer"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.provider.recipe.path = "recipe/other.json".into();
        assert!(Store::create(&temporary.path().join("recipe"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.materialization.request.mode = 0o644;
        assert!(Store::create(&temporary.path().join("request-mode"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.materialization.manifest.path = "native/MANIFEST.json".into();
        assert!(Store::create(&temporary.path().join("manifest-path"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.materialization.client_public.bytes = 107;
        assert!(Store::create(&temporary.path().join("client-bytes"), invalid).is_err());

        let mut invalid = binding();
        invalid
            .routes
            .native
            .materialization
            .client_public
            .blob_sha256 = D.into();
        assert!(Store::create(&temporary.path().join("client-route-swap"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.materialization.client_public.comment =
            "orchard-p105-client-654321".into();
        assert!(Store::create(&temporary.path().join("client-comment"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.materialization.host_public.algorithm = "ssh-rsa".into();
        assert!(Store::create(&temporary.path().join("host-algorithm"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.host_key.sha256 = C.into();
        assert!(Store::create(&temporary.path().join("host-key"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.inputs.ibec_raw.bytes -= 1;
        assert!(Store::create(&temporary.path().join("ibec-bytes"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.inputs.ibec_raw.sha256 = C.into();
        assert!(Store::create(&temporary.path().join("ibec-hash"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.native.inputs.ramdisk.mode = 0o644;
        assert!(Store::create(&temporary.path().join("ramdisk-mode-v2"), invalid).is_err());

        let mut invalid = binding();
        invalid.routes.linux.authorized_keys.sha256 = D.into();
        assert!(Store::create(&temporary.path().join("linux-key-receipt"), invalid).is_err());

        let mut invalid = binding();
        std::mem::swap(
            &mut invalid.routes.native.inputs.devicetree_img3.sha256,
            &mut invalid.routes.native.inputs.kernelcache_img3.sha256,
        );
        assert!(Store::create(&temporary.path().join("role-hash-swap"), invalid).is_err());

        let directory = temporary.path().join("run");
        let store = Store::create(&directory, expected.clone()).unwrap();
        drop(store);

        let mut another_request = expected.clone();
        another_request.routes.native.materialization.request.sha256 = E.into();
        assert_eq!(
            Store::open(&directory, &another_request).unwrap_err().code,
            Code::DeviceChanged
        );

        let mut another_key = expected.clone();
        another_key
            .routes
            .native
            .materialization
            .client_public
            .blob_sha256 = D.into();
        another_key.routes.linux.authorized_key_blob_sha256 = D.into();
        another_key.routes.linux.boot_payload_sha256 =
            linux_boot_payload_sha256(&another_key).unwrap();
        assert_eq!(
            Store::open(&directory, &another_key).unwrap_err().code,
            Code::DeviceChanged
        );

        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["binding"]["routes"]["native"]["materialization"]["request"]
                ["sha256"] = Value::String(E.into());
        });
        assert_eq!(
            Store::open(&directory, &expected).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn persist_failures_at_each_begin_stage_have_safe_durable_states() {
        for stage in [
            PersistStage::TempFsync,
            PersistStage::Rename,
            PersistStage::DirectoryFsync,
            PersistStage::Readback,
        ] {
            let temporary = tempfile::tempdir().unwrap();
            let directory = temporary.path().join("run");
            let expected = binding();
            let mut store = Store::create(&directory, expected.clone()).unwrap();
            complete(&mut store, Operation::IosPrepare);
            complete(&mut store, Operation::IosPlan);
            approve(&mut store, Operation::IosShrink);
            store.fail_next_persist_at(stage);
            assert!(store
                .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
                .is_err());
            assert!(store
                .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
                .is_err());
            drop(store);

            let store = Store::open(&directory, &expected).unwrap();
            if stage == PersistStage::TempFsync {
                assert_eq!(store.current().unwrap().state, PhaseState::Approved);
                assert_eq!(store.journal().outcome, RunOutcome::Active);
            } else {
                assert_eq!(
                    store.current().unwrap().state,
                    PhaseState::InspectionRequired
                );
                assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
            }
        }
    }

    #[test]
    fn persist_failures_at_each_finish_stage_never_redispatch_a_mutation() {
        for stage in [
            PersistStage::TempFsync,
            PersistStage::Rename,
            PersistStage::DirectoryFsync,
            PersistStage::Readback,
        ] {
            let temporary = tempfile::tempdir().unwrap();
            let directory = temporary.path().join("run");
            let expected = binding();
            let mut store = Store::create(&directory, expected.clone()).unwrap();
            complete(&mut store, Operation::IosPrepare);
            complete(&mut store, Operation::IosPlan);
            approve(&mut store, Operation::IosShrink);
            store
                .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
                .unwrap();
            store.fail_next_persist_at(stage);
            assert!(store
                .finish(
                    Operation::IosShrink,
                    terminal(Operation::IosShrink, TerminalOutcome::Ok),
                )
                .is_err());
            assert!(store
                .finish(
                    Operation::IosShrink,
                    terminal(Operation::IosShrink, TerminalOutcome::Ok),
                )
                .is_err());
            drop(store);

            let store = Store::open(&directory, &expected).unwrap();
            if stage == PersistStage::TempFsync {
                assert_eq!(
                    store.current().unwrap().state,
                    PhaseState::InspectionRequired
                );
            } else {
                assert_eq!(
                    store.current().unwrap().operation,
                    Operation::IosCollectTicket
                );
                assert_eq!(store.journal().phases[2].state, PhaseState::Completed);
            }
        }
    }

    #[test]
    fn entry_inspection_is_durable_for_read_only_and_mutation_phases() {
        let temporary = tempfile::tempdir().unwrap();
        let expected = binding();
        let read_only = temporary.path().join("read-only");
        let mut store = Store::create(&read_only, expected.clone()).unwrap();
        store
            .block_entry(
                Operation::IosPrepare,
                EntryInspectionBinding {
                    receipt_sha256: A.into(),
                },
            )
            .unwrap();
        assert_eq!(store.journal().outcome, RunOutcome::InspectionRequired);
        drop(store);
        let reopened = Store::open(&read_only, &expected).unwrap();
        assert_eq!(
            reopened.current().unwrap().state,
            PhaseState::InspectionRequired
        );
        assert_eq!(
            reopened.current().unwrap().entry_inspection,
            Some(EntryInspectionBinding {
                receipt_sha256: A.into(),
            })
        );

        for approved in [false, true] {
            let directory = temporary.path().join(format!("mutation-{approved}"));
            let mut store = Store::create(&directory, expected.clone()).unwrap();
            complete(&mut store, Operation::IosPrepare);
            complete(&mut store, Operation::IosPlan);
            if approved {
                approve(&mut store, Operation::IosShrink);
            }
            store
                .block_entry(
                    Operation::IosShrink,
                    EntryInspectionBinding {
                        receipt_sha256: B.into(),
                    },
                )
                .unwrap();
            drop(store);
            let reopened = Store::open(&directory, &expected).unwrap();
            assert_eq!(
                reopened.current().unwrap().state,
                PhaseState::InspectionRequired
            );
        }

        let install = temporary.path().join("install");
        let mut store = Store::create(&install, expected.clone()).unwrap();
        complete_until_install(&mut store);
        store
            .block_entry(
                Operation::OrchardInstall,
                EntryInspectionBinding {
                    receipt_sha256: C.into(),
                },
            )
            .unwrap();
        assert!(store.journal().install_layout.is_none());
        drop(store);
        assert_eq!(
            Store::open(&install, &expected)
                .unwrap()
                .current()
                .unwrap()
                .state,
            PhaseState::InspectionRequired
        );
    }

    #[test]
    fn entry_inspection_rejects_the_wrong_phase_and_malformed_receipt() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        assert_eq!(
            store
                .block_entry(
                    Operation::IosPlan,
                    EntryInspectionBinding {
                        receipt_sha256: A.into(),
                    },
                )
                .unwrap_err()
                .code,
            Code::Refused
        );
        store
            .block_entry(
                Operation::IosPrepare,
                EntryInspectionBinding {
                    receipt_sha256: A.into(),
                },
            )
            .unwrap();
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][0]["entry_inspection"]["receipt_sha256"] =
                Value::String("changed".into());
        });
        assert!(Store::open(&directory, &expected).is_err());
    }

    #[test]
    fn mutation_status_cannot_clear_attached_entry_inspection() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("run");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);

        let mut store = Store::open(&directory, &expected).unwrap();
        store
            .attach_entry_inspection(
                Operation::IosShrink,
                EntryInspectionBinding {
                    receipt_sha256: A.into(),
                },
            )
            .unwrap();
        assert_eq!(
            store
                .resolve_mutation(
                    &status(MutationState::NotStarted, "ios-shrink"),
                    resolution(),
                )
                .unwrap_err()
                .code,
            Code::Refused
        );
        drop(store);
        let mut reopened = Store::open(&directory, &expected).unwrap();
        assert_eq!(
            reopened.current().unwrap().entry_inspection,
            Some(EntryInspectionBinding {
                receipt_sha256: A.into(),
            })
        );
        assert_eq!(
            reopened
                .attach_entry_inspection(
                    Operation::IosShrink,
                    EntryInspectionBinding {
                        receipt_sha256: B.into(),
                    },
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    fn rewrite_outer_receipt(path: &Path, mutate: impl FnOnce(&mut Value)) {
        let mut value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        mutate(&mut value);
        let mut body = value.as_object().unwrap().clone();
        body.remove("receipt_sha256");
        value["receipt_sha256"] =
            Value::String(hex_digest(&canonical_bytes(&Value::Object(body)).unwrap()));
        fs::write(path, canonical_bytes(&value).unwrap()).unwrap();
    }

    #[test]
    fn recomputed_outer_receipt_cannot_hide_cross_field_tampering() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("identity");
        let expected = binding();
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][0]["attempts"][0]["terminal"]["identity"]
                ["session_sha256"] = Value::String(D.into());
        });
        assert!(Store::open(&directory, &expected).is_err());

        let directory = temporary.path().join("ledger");
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        complete(&mut store, Operation::IosShrink);
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][2]["attempts"][0]["dispatch"]["ledger_key"] =
                Value::String(A.into());
            value["journal"]["phases"][2]["attempts"][0]["terminal"]["mutation"]["ledger_key"] =
                Value::String(A.into());
        });
        assert!(Store::open(&directory, &expected).is_err());

        let directory = temporary.path().join("status");
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        store
            .resolve_mutation(
                &status(MutationState::Completed, "ios-shrink"),
                resolution(),
            )
            .unwrap();
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][2]["attempts"][0]["status"]["terminal_receipt_sha256"] =
                Value::Null;
        });
        assert!(Store::open(&directory, &expected).is_err());

        let directory = temporary.path().join("status-plan");
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        approve(&mut store, Operation::IosShrink);
        store
            .begin(Operation::IosShrink, dispatch(Operation::IosShrink))
            .unwrap();
        drop(store);
        let mut store = Store::open(&directory, &expected).unwrap();
        store
            .resolve_mutation(
                &status(MutationState::Completed, "ios-shrink"),
                resolution(),
            )
            .unwrap();
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][2]["attempts"][0]["status"]["plan_id"] =
                Value::String(E.into());
        });
        assert!(Store::open(&directory, &expected).is_err());

        let directory = temporary.path().join("phase");
        let mut store = Store::create(&directory, expected.clone()).unwrap();
        complete(&mut store, Operation::IosPrepare);
        complete(&mut store, Operation::IosPlan);
        complete(&mut store, Operation::IosShrink);
        drop(store);
        rewrite_outer_receipt(&directory.join(JOURNAL), |value| {
            value["journal"]["phases"][2]["state"] = Value::String("pending".into());
            value["journal"]["outcome"] = Value::String("active".into());
        });
        assert!(Store::open(&directory, &expected).is_err());
    }
}
