//! Durable recovery-to-iOS transition intents for the P105 resize sequence.
//!
//! A reboot leaves no safe replay signal. This ledger publishes the exact
//! request before the backend submits it, then admits only observation. An
//! exact iOS identity completes the edge. Seeing the retained source recovery
//! after an uncertain submission stops the run for inspection.

use super::entry::{EntryRoute, ProvedIdentity};
use super::journal::{IdentityBinding, Operation, RunBinding};
use super::run_discovery::{RunDisposition, RunLease};
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

const KIND: &str = "orchard.external-resize-mode-transitions.v1";
const SCHEMA: u32 = 1;
const LEDGER: &str = "mode-transitions.json";
const LOCK: &str = "mode-transitions.lock";
const INTENT_KIND: &str = "orchard.external-resize-mode-transition-intent.v1";
const MAX_BYTES: u64 = 64 << 10;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const EDGES: [(Operation, Operation); 3] = [
    (Operation::NativeProve, Operation::LinuxPreflight),
    (Operation::LinuxPreflight, Operation::LinuxApply),
    (Operation::LinuxApply, Operation::IosVerify),
];

/// One admitted recovery-to-iOS edge in the nine-operation sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Edge {
    NativeToLinuxPreflight,
    LinuxPreflightToLinuxApply,
    LinuxApplyToIosVerify,
}

impl Edge {
    pub fn source(self) -> Operation {
        edge_pair(self).0
    }

    pub fn destination(self) -> Operation {
        edge_pair(self).1
    }
}

/// An opaque handle for one ledger-bound transition record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionHandle {
    edge: Edge,
}

impl TransitionHandle {
    pub fn edge(self) -> Edge {
        self.edge
    }
}

/// What the backend may do after opening an exact transition record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginDisposition {
    /// The intent is durable. The caller may submit this reboot once.
    Dispatch {
        handle: TransitionHandle,
        ledger_receipt_sha256: String,
    },
    /// An intent already exists. The caller may only observe the target.
    ObserveOnly {
        handle: TransitionHandle,
        ledger_receipt_sha256: String,
    },
    /// This edge already reached the exact iOS identity.
    Completed {
        handle: TransitionHandle,
        ios_identity: IdentityBinding,
        ledger_receipt_sha256: String,
    },
    InspectionRequired {
        handle: TransitionHandle,
        ledger_receipt_sha256: String,
    },
}

/// A target observation after a durable reboot intent.
#[derive(Debug, Clone, Copy)]
pub enum ObservedEndpoint<'proof> {
    Ios {
        proof: &'proof ProvedIdentity,
    },
    SourceRecovery {
        proof: &'proof ProvedIdentity,
        boot_id: &'proof str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservationDisposition {
    Completed {
        ios_identity: IdentityBinding,
        ledger_receipt_sha256: String,
    },
    InspectionRequired {
        ledger_receipt_sha256: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TransitionState {
    IntentPublished,
    Completed,
    InspectionRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionRecord {
    pub run_binding_sha256: String,
    pub source_operation: Operation,
    pub destination_operation: Operation,
    pub source_identity: IdentityBinding,
    pub source_boot_id: String,
    pub reboot_request_sha256: String,
    state: TransitionState,
    pub ios_identity: Option<IdentityBinding>,
}

impl TransitionRecord {
    pub fn completed(&self) -> bool {
        self.state == TransitionState::Completed
    }

    pub fn inspection_required(&self) -> bool {
        self.state == TransitionState::InspectionRequired
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    kind: String,
    schema: u32,
    run_binding_sha256: String,
    lock_identity_sha256: String,
    records: Vec<TransitionRecord>,
    receipt_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentAnchor {
    kind: String,
    schema: u32,
    edge: Edge,
    run_binding_sha256: String,
    source_operation: Operation,
    destination_operation: Operation,
    source_identity: IdentityBinding,
    source_boot_id: String,
    reboot_request_sha256: String,
    receipt_sha256: String,
}

/// Holds the selected run and transition locks for the backend lifetime.
///
/// The ledger cannot outlive its per-target run authority.
///
/// ```compile_fail
/// use orchard_runtime::external_resize::journal::RunBinding;
/// use orchard_runtime::external_resize::mode_transition::Store;
/// use orchard_runtime::external_resize::run_discovery::RunLease;
///
/// fn drop_lease_while_store_is_live(lease: RunLease, binding: &RunBinding) {
///     let store = Store::open_or_create(&lease, binding).unwrap();
///     drop(lease);
///     drop(store);
/// }
/// ```
#[derive(Debug)]
pub struct Store<'lease> {
    _lease: &'lease RunLease,
    directory_path: PathBuf,
    directory: File,
    lock: File,
    binding: RunBinding,
    stored: Stored,
    poisoned: bool,
    #[cfg(test)]
    fail_at: Option<PersistStage>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistStage {
    TempFsync,
    Rename,
    DirectoryFsync,
    Readback,
    AnchorTempFsync,
    AnchorRename,
    AnchorDirectoryFsync,
    AnchorReadback,
}

#[cfg(test)]
impl PersistStage {
    fn ledger(self) -> bool {
        matches!(
            self,
            Self::TempFsync | Self::Rename | Self::DirectoryFsync | Self::Readback
        )
    }

    fn anchor(self) -> bool {
        !self.ledger()
    }
}

impl<'lease> Store<'lease> {
    /// Opens the ledger selected by `lease`. A missing ledger is created only
    /// for a new run, so a resumed run cannot silently discard prior intents.
    pub fn open_or_create(lease: &'lease RunLease, binding: &RunBinding) -> Result<Self> {
        if lease.run_id() != binding.run_id || lease.target() != &binding.target {
            return Err(Error::new(
                Code::DeviceChanged,
                "the mode-transition ledger belongs to another resize run",
            ));
        }
        let directory_path = lease.directory().to_owned();
        let directory = open_private_directory(&directory_path)?;
        validate_directory_identity(&directory_path, &directory)?;
        let lock = open_lock(&directory)?;
        let lock_identity_sha256 = lock_identity_sha256(&lock)?;
        let run_binding_sha256 = binding_sha256(binding)?;
        let existing = file_state_at(&directory, LEDGER)?;
        let stored = match existing {
            FileState::Present => {
                let stored = decode(&read_bounded_at(&directory, LEDGER)?)?;
                if stored.run_binding_sha256 != run_binding_sha256 {
                    return Err(Error::new(
                        Code::DeviceChanged,
                        "the mode-transition ledger binding changed",
                    ));
                }
                stored
            }
            FileState::Absent if lease.preparing() || lease.disposition() == RunDisposition::New => Stored {
                kind: KIND.into(),
                schema: SCHEMA,
                run_binding_sha256,
                lock_identity_sha256,
                records: Vec::new(),
                receipt_sha256: String::new(),
            },
            FileState::Absent => {
                return Err(Error::new(
                    Code::Refused,
                    "the resumed resize run has no mode-transition ledger",
                ))
            }
        };
        let mut store = Self {
            _lease: lease,
            directory_path,
            directory,
            lock,
            binding: binding.clone(),
            stored,
            poisoned: false,
            #[cfg(test)]
            fail_at: None,
        };
        if existing == FileState::Absent {
            store.persist(None)?;
        } else {
            validate_stored(&store.stored, &store.binding, &store.lock)?;
        }
        store.validate_anchors()?;
        Ok(store)
    }

    pub fn receipt_sha256(&self) -> &str {
        &self.stored.receipt_sha256
    }

    pub fn record(&mut self, edge: Edge) -> Result<Option<&TransitionRecord>> {
        self.refresh()?;
        Ok(self.stored.records.get(edge_index(edge)))
    }

    /// Publishes an exact reboot intent. `Dispatch` is returned once. Every
    /// subsequent call for the same record returns observation-only state.
    pub fn begin(
        &mut self,
        edge: Edge,
        source_proof: &ProvedIdentity,
        source_boot_id: &str,
        reboot_request_sha256: &str,
    ) -> Result<BeginDisposition> {
        self.refresh()?;
        let source_identity = source_proof.validate_for(&self.binding, source_route(edge))?;
        validate_source_identity(&source_identity)?;
        require_proof_boot_id(source_proof, source_boot_id)?;
        require_boot_id(source_boot_id)?;
        require_sha(reboot_request_sha256, "reboot request")?;
        let index = edge_index(edge);
        let handle = TransitionHandle { edge };
        if let Some(existing) = self.stored.records.get(index).cloned() {
            require_same_request(
                &existing,
                edge,
                &source_identity,
                source_boot_id,
                reboot_request_sha256,
            )?;
            self.ensure_anchor(edge)?;
            return Ok(match existing.state {
                TransitionState::IntentPublished => BeginDisposition::ObserveOnly {
                    handle,
                    ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                },
                TransitionState::Completed => BeginDisposition::Completed {
                    handle,
                    ios_identity: existing
                        .ios_identity
                        .clone()
                        .expect("validated completed transition"),
                    ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                },
                TransitionState::InspectionRequired => BeginDisposition::InspectionRequired {
                    handle,
                    ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                },
            });
        }
        if self.stored.records.len() != index {
            return Err(Error::new(
                Code::Refused,
                "the mode transition is not the next admitted edge",
            ));
        }
        if self
            .stored
            .records
            .last()
            .is_some_and(|record| record.state != TransitionState::Completed)
        {
            return Err(Error::new(
                Code::Refused,
                "the preceding mode transition is incomplete",
            ));
        }
        let before = self.stored.clone();
        self.stored.records.push(TransitionRecord {
            run_binding_sha256: self.stored.run_binding_sha256.clone(),
            source_operation: edge.source(),
            destination_operation: edge.destination(),
            source_identity,
            source_boot_id: source_boot_id.into(),
            reboot_request_sha256: reboot_request_sha256.into(),
            state: TransitionState::IntentPublished,
            ios_identity: None,
        });
        self.persist(Some(&before))?;
        self.ensure_anchor(edge)?;
        Ok(BeginDisposition::Dispatch {
            handle,
            ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
        })
    }

    /// Records the target observed after an intent. The exact source recovery
    /// becomes inspection-required because reboot submission was uncertain.
    pub fn observe(
        &mut self,
        handle: TransitionHandle,
        observation: ObservedEndpoint<'_>,
    ) -> Result<ObservationDisposition> {
        self.refresh()?;
        let index = edge_index(handle.edge);
        let existing = self
            .stored
            .records
            .get(index)
            .ok_or_else(|| refused("the mode transition has no durable intent"))?;
        match existing.state {
            TransitionState::Completed => {
                let ios_identity = existing
                    .ios_identity
                    .clone()
                    .expect("validated completed transition");
                return match observation {
                    ObservedEndpoint::Ios { proof }
                        if proof.validate_for(&self.binding, EntryRoute::Ios)? == ios_identity =>
                    {
                        Ok(ObservationDisposition::Completed {
                            ios_identity,
                            ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                        })
                    }
                    _ => Err(Error::new(
                        Code::DeviceChanged,
                        "the completed mode-transition identity changed",
                    )),
                };
            }
            TransitionState::InspectionRequired => {
                return Ok(ObservationDisposition::InspectionRequired {
                    ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                })
            }
            TransitionState::IntentPublished => {}
        }

        let before = self.stored.clone();
        let record = self
            .stored
            .records
            .get_mut(index)
            .expect("transition checked above");
        let disposition = match observation {
            ObservedEndpoint::Ios { proof } => {
                let identity = proof.validate_for(&self.binding, EntryRoute::Ios)?;
                validate_ios_identity(&identity)?;
                record.state = TransitionState::Completed;
                record.ios_identity = Some(identity.clone());
                self.persist(Some(&before))?;
                ObservationDisposition::Completed {
                    ios_identity: identity,
                    ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                }
            }
            ObservedEndpoint::SourceRecovery { proof, boot_id } => {
                let identity = proof.validate_for(&self.binding, source_route(handle.edge))?;
                require_proof_boot_id(proof, boot_id)?;
                if identity != record.source_identity || boot_id != record.source_boot_id {
                    return Err(Error::new(
                        Code::DeviceChanged,
                        "the observed recovery differs from the transition source",
                    ));
                }
                record.state = TransitionState::InspectionRequired;
                record.ios_identity = None;
                self.persist(Some(&before))?;
                ObservationDisposition::InspectionRequired {
                    ledger_receipt_sha256: self.stored.receipt_sha256.clone(),
                }
            }
        };
        Ok(disposition)
    }

    fn refresh(&mut self) -> Result<()> {
        self.require_usable()?;
        self.validate_authority()?;
        let stored = decode(&read_bounded_at(&self.directory, LEDGER)?)?;
        validate_stored(&stored, &self.binding, &self.lock)?;
        self.stored = stored;
        self.validate_anchors()?;
        Ok(())
    }

    fn validate_anchors(&self) -> Result<()> {
        let mut anchored = 0usize;
        let mut saw_missing = false;
        for index in 0..EDGES.len() {
            let name = anchor_name(index);
            match file_state_at(&self.directory, &name)? {
                FileState::Present if saw_missing => {
                    return Err(format_error(
                        "the mode-transition intent anchors have a gap",
                    ))
                }
                FileState::Present => {
                    let anchor = decode_anchor(&read_bounded_at(&self.directory, &name)?)?;
                    let record = self.stored.records.get(index).ok_or_else(|| {
                        Error::new(
                            Code::DeviceChanged,
                            "the mode-transition ledger rolled back below a durable intent",
                        )
                    })?;
                    validate_anchor(&anchor, index, record, &self.stored.run_binding_sha256)?;
                    anchored += 1;
                }
                FileState::Absent => saw_missing = true,
            }
        }
        if self.stored.records.len() > anchored + 1 {
            return Err(format_error(
                "the mode-transition ledger has unanchored intent history",
            ));
        }
        if let Some(record) = self.stored.records.get(anchored) {
            if record.state != TransitionState::IntentPublished {
                return Err(format_error(
                    "a terminal mode transition has no durable intent anchor",
                ));
            }
        }
        Ok(())
    }

    fn ensure_anchor(&mut self, edge: Edge) -> Result<()> {
        let index = edge_index(edge);
        let record = self
            .stored
            .records
            .get(index)
            .ok_or_else(|| refused("the mode transition has no durable intent"))?;
        let anchor = anchor_for(edge, record)?;
        let name = anchor_name(index);
        match file_state_at(&self.directory, &name)? {
            FileState::Present => {
                let existing = decode_anchor(&read_bounded_at(&self.directory, &name)?)?;
                if existing != anchor {
                    self.poisoned = true;
                    return Err(Error::new(
                        Code::DeviceChanged,
                        "the durable mode-transition intent anchor changed",
                    ));
                }
                Ok(())
            }
            FileState::Absent => self.persist_anchor(&name, &anchor),
        }
    }

    fn persist_anchor(&mut self, name: &str, anchor: &IntentAnchor) -> Result<()> {
        self.require_usable()?;
        self.validate_authority()?;
        let bytes = encode_anchor(anchor)?;
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = format!(
            ".mode-transition-intent.{}.{}.tmp",
            std::process::id(),
            sequence
        );
        #[cfg(test)]
        let fail_at = self
            .fail_at
            .filter(|stage| stage.anchor())
            .and_then(|_| self.fail_at.take());
        let result = (|| {
            let mut file = create_private_at(&self.directory, &temporary)?;
            file.write_all(&bytes).context(&temporary)?;
            file.sync_all().context(&temporary)?;
            validate_private_file_at(&self.directory, &temporary, &file, bytes.len() as u64)?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::AnchorTempFsync)?;
            if file_state_at(&self.directory, name)? != FileState::Absent {
                return Err(refused("the mode-transition intent anchor already exists"));
            }
            rename_at(&self.directory, &temporary, name)?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::AnchorRename)?;
            self.directory
                .sync_all()
                .context(self.directory_path.display())?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::AnchorDirectoryFsync)?;
            let durable = decode_anchor(&read_bounded_at(&self.directory, name)?)?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::AnchorReadback)?;
            if durable != *anchor {
                return Err(format_error(
                    "the durable mode-transition intent anchor changed after publication",
                ));
            }
            self.validate_authority()
        })();
        if result.is_err() {
            let _ = unlink_at(&self.directory, &temporary);
            self.poisoned = true;
        }
        result
    }

    fn require_usable(&self) -> Result<()> {
        if self.poisoned {
            return Err(refused(
                "the mode-transition ledger failed to persist and cannot continue",
            ));
        }
        Ok(())
    }

    fn validate_authority(&self) -> Result<()> {
        if self._lease.run_id() != self.binding.run_id
            || self._lease.target() != &self.binding.target
            || self._lease.directory() != self.directory_path
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the mode-transition run lease changed",
            ));
        }
        validate_directory_identity(&self.directory_path, &self.directory)?;
        validate_private_file_at(&self.directory, LOCK, &self.lock, 0)?;
        if lock_identity_sha256(&self.lock)? != self.stored.lock_identity_sha256 {
            return Err(Error::new(
                Code::DeviceChanged,
                "the mode-transition lock identity changed",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn fail_next_persist_at(&mut self, stage: PersistStage) {
        self.fail_at = Some(stage);
    }

    fn persist(&mut self, expected: Option<&Stored>) -> Result<()> {
        self.require_usable()?;
        self.validate_authority()?;
        if let Some(expected) = expected {
            let current = decode(&read_bounded_at(&self.directory, LEDGER)?)?;
            if &current != expected {
                self.poisoned = true;
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the durable mode-transition ledger changed",
                ));
            }
        } else if file_state_at(&self.directory, LEDGER)? != FileState::Absent {
            self.poisoned = true;
            return Err(refused("the mode-transition ledger already exists"));
        }
        let (encoded, bytes) = encode(&self.stored)?;
        validate_stored(&encoded, &self.binding, &self.lock)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::new(
                Code::TooLarge,
                "the mode-transition ledger exceeds its size limit",
            ));
        }
        #[cfg(test)]
        let fail_at = self
            .fail_at
            .filter(|stage| stage.ledger())
            .and_then(|_| self.fail_at.take());
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = format!(".mode-transitions.{}.{}.tmp", std::process::id(), sequence);
        let result = (|| {
            let mut file = create_private_at(&self.directory, &temporary)?;
            file.write_all(&bytes).context(&temporary)?;
            file.sync_all().context(&temporary)?;
            validate_private_file_at(&self.directory, &temporary, &file, bytes.len() as u64)?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::TempFsync)?;
            rename_at(&self.directory, &temporary, LEDGER)?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::Rename)?;
            self.directory
                .sync_all()
                .context(self.directory_path.display())?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::DirectoryFsync)?;
            let durable = decode(&read_bounded_at(&self.directory, LEDGER)?)?;
            #[cfg(test)]
            inject_failure(fail_at, PersistStage::Readback)?;
            if durable != encoded {
                return Err(format_error(
                    "the durable mode-transition ledger changed after publication",
                ));
            }
            validate_stored(&durable, &self.binding, &self.lock)?;
            self.validate_authority()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlink_at(&self.directory, &temporary);
            self.poisoned = true;
        } else {
            self.stored = encoded;
        }
        result
    }
}

impl Drop for Store<'_> {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

#[cfg(test)]
fn inject_failure(fail_at: Option<PersistStage>, stage: PersistStage) -> Result<()> {
    if fail_at == Some(stage) {
        return Err(Error::new(
            Code::Io,
            format!("injected mode-transition persistence failure after {stage:?}"),
        ));
    }
    Ok(())
}

fn edge_pair(edge: Edge) -> (Operation, Operation) {
    EDGES[edge_index(edge)]
}

fn edge_index(edge: Edge) -> usize {
    match edge {
        Edge::NativeToLinuxPreflight => 0,
        Edge::LinuxPreflightToLinuxApply => 1,
        Edge::LinuxApplyToIosVerify => 2,
    }
}

fn source_route(edge: Edge) -> EntryRoute {
    match edge {
        Edge::NativeToLinuxPreflight => EntryRoute::Native,
        Edge::LinuxPreflightToLinuxApply | Edge::LinuxApplyToIosVerify => EntryRoute::Linux,
    }
}

fn require_proof_boot_id(proof: &ProvedIdentity, source_boot_id: &str) -> Result<()> {
    if let Some(proved) = proof.linux_boot_id() {
        if proved != source_boot_id {
            return Err(Error::new(
                Code::DeviceChanged,
                "the proved Linux recovery boot ID changed",
            ));
        }
    }
    Ok(())
}

fn anchor_name(index: usize) -> String {
    format!("mode-transition-intent-{index}.json")
}

fn anchor_for(edge: Edge, record: &TransitionRecord) -> Result<IntentAnchor> {
    let mut anchor = IntentAnchor {
        kind: INTENT_KIND.into(),
        schema: SCHEMA,
        edge,
        run_binding_sha256: record.run_binding_sha256.clone(),
        source_operation: record.source_operation,
        destination_operation: record.destination_operation,
        source_identity: record.source_identity.clone(),
        source_boot_id: record.source_boot_id.clone(),
        reboot_request_sha256: record.reboot_request_sha256.clone(),
        receipt_sha256: String::new(),
    };
    anchor.receipt_sha256 = anchor_receipt(&anchor)?;
    Ok(anchor)
}

fn validate_anchor(
    anchor: &IntentAnchor,
    index: usize,
    record: &TransitionRecord,
    run_binding_sha256: &str,
) -> Result<()> {
    let edge = [
        Edge::NativeToLinuxPreflight,
        Edge::LinuxPreflightToLinuxApply,
        Edge::LinuxApplyToIosVerify,
    ][index];
    if anchor.kind != INTENT_KIND
        || anchor.schema != SCHEMA
        || anchor.edge != edge
        || anchor.run_binding_sha256 != run_binding_sha256
        || anchor.source_operation != record.source_operation
        || anchor.destination_operation != record.destination_operation
        || anchor.source_identity != record.source_identity
        || anchor.source_boot_id != record.source_boot_id
        || anchor.reboot_request_sha256 != record.reboot_request_sha256
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the durable mode-transition intent anchor changed",
        ));
    }
    require_sha(&anchor.receipt_sha256, "mode-transition intent receipt")?;
    if anchor.receipt_sha256 != anchor_receipt(anchor)? {
        return Err(format_error(
            "the mode-transition intent anchor receipt is corrupt",
        ));
    }
    Ok(())
}

fn anchor_receipt(anchor: &IntentAnchor) -> Result<String> {
    let mut value = serde_json::to_value(anchor).map_err(|error| {
        format_error(format!(
            "cannot encode mode-transition intent anchor: {error}",
        ))
    })?;
    value
        .as_object_mut()
        .expect("intent anchor object")
        .remove("receipt_sha256");
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn encode_anchor(anchor: &IntentAnchor) -> Result<Vec<u8>> {
    validate_anchor_shape(anchor)?;
    let bytes = canonical_bytes(&serde_json::to_value(anchor).map_err(|error| {
        format_error(format!(
            "cannot encode mode-transition intent anchor: {error}",
        ))
    })?)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the mode-transition intent anchor exceeds its size limit",
        ));
    }
    Ok(bytes)
}

fn decode_anchor(bytes: &[u8]) -> Result<IntentAnchor> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!(
            "the mode-transition intent anchor is invalid JSON: {error}",
        ))
    })?;
    if canonical_bytes(&value)? != bytes {
        return Err(format_error(
            "the mode-transition intent anchor is not canonical JSON",
        ));
    }
    let anchor: IntentAnchor = serde_json::from_value(value).map_err(|error| {
        format_error(format!(
            "the mode-transition intent anchor fields are invalid: {error}",
        ))
    })?;
    validate_anchor_shape(&anchor)?;
    Ok(anchor)
}

fn validate_anchor_shape(anchor: &IntentAnchor) -> Result<()> {
    if anchor.kind != INTENT_KIND || anchor.schema != SCHEMA {
        return Err(format_error(
            "the mode-transition intent anchor kind or schema is unsupported",
        ));
    }
    require_sha(&anchor.run_binding_sha256, "intent run binding")?;
    require_sha(&anchor.receipt_sha256, "mode-transition intent receipt")?;
    require_sha(&anchor.reboot_request_sha256, "reboot request")?;
    require_boot_id(&anchor.source_boot_id)?;
    validate_source_identity(&anchor.source_identity)?;
    if anchor.source_operation != anchor.edge.source()
        || anchor.destination_operation != anchor.edge.destination()
        || anchor.receipt_sha256 != anchor_receipt(anchor)?
    {
        return Err(format_error(
            "the mode-transition intent anchor is inconsistent",
        ));
    }
    Ok(())
}

fn require_same_request(
    record: &TransitionRecord,
    edge: Edge,
    source_identity: &IdentityBinding,
    source_boot_id: &str,
    reboot_request_sha256: &str,
) -> Result<()> {
    if record.source_operation != edge.source()
        || record.destination_operation != edge.destination()
        || &record.source_identity != source_identity
        || record.source_boot_id != source_boot_id
        || record.reboot_request_sha256 != reboot_request_sha256
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the retained mode-transition request changed",
        ));
    }
    Ok(())
}

fn validate_stored(stored: &Stored, binding: &RunBinding, lock: &File) -> Result<()> {
    if stored.kind != KIND || stored.schema != SCHEMA {
        return Err(format_error(
            "the mode-transition ledger kind or schema is unsupported",
        ));
    }
    let binding_sha256 = binding_sha256(binding)?;
    if stored.run_binding_sha256 != binding_sha256 {
        return Err(Error::new(
            Code::DeviceChanged,
            "the mode-transition ledger belongs to another resize run",
        ));
    }
    require_sha(&stored.lock_identity_sha256, "mode-transition lock identity")?;
    if stored.lock_identity_sha256 != lock_identity_sha256(lock)? {
        return Err(Error::new(
            Code::DeviceChanged,
            "the mode-transition lock identity changed",
        ));
    }
    if stored.records.len() > EDGES.len() {
        return Err(format_error(
            "the mode-transition ledger has too many records",
        ));
    }
    for (index, record) in stored.records.iter().enumerate() {
        let (source, destination) = EDGES[index];
        if record.run_binding_sha256 != binding_sha256
            || record.source_operation != source
            || record.destination_operation != destination
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the mode-transition operation inventory changed",
            ));
        }
        validate_source_identity(&record.source_identity)?;
        require_boot_id(&record.source_boot_id)?;
        require_sha(&record.reboot_request_sha256, "reboot request")?;
        match record.state {
            TransitionState::IntentPublished | TransitionState::InspectionRequired
                if record.ios_identity.is_none() => {}
            TransitionState::Completed if record.ios_identity.is_some() => {
                validate_ios_identity(record.ios_identity.as_ref().unwrap())?;
            }
            _ => return Err(format_error("the mode-transition state is inconsistent")),
        }
        if index + 1 < stored.records.len() && record.state != TransitionState::Completed {
            return Err(format_error(
                "a later mode transition follows an incomplete edge",
            ));
        }
    }
    require_sha(&stored.receipt_sha256, "mode-transition ledger receipt")
}

fn validate_source_identity(identity: &IdentityBinding) -> Result<()> {
    let Some(boot) = identity.boot_sha256.as_deref() else {
        return Err(format_error(
            "the mode-transition source has no recovery boot identity",
        ));
    };
    require_sha(boot, "source recovery boot")?;
    require_sha(&identity.session_sha256, "source recovery session")
}

fn validate_ios_identity(identity: &IdentityBinding) -> Result<()> {
    if identity.boot_sha256.is_some() {
        return Err(format_error(
            "the mode-transition destination is not an iOS identity",
        ));
    }
    require_sha(&identity.session_sha256, "iOS session")
}

fn require_boot_id(value: &str) -> Result<()> {
    let valid = value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        });
    if !valid {
        return Err(format_error(
            "the mode-transition source boot ID is not canonical",
        ));
    }
    Ok(())
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!(
            "the {name} is not a lowercase SHA-256",
        )));
    }
    Ok(())
}

fn binding_sha256(binding: &RunBinding) -> Result<String> {
    let value = serde_json::to_value(binding)
        .map_err(|error| format_error(format!("cannot encode resize run binding: {error}")))?;
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn encode(stored: &Stored) -> Result<(Stored, Vec<u8>)> {
    let mut value = serde_json::to_value(stored)
        .map_err(|error| format_error(format!("cannot encode mode-transition ledger: {error}")))?;
    value
        .as_object_mut()
        .expect("stored ledger object")
        .remove("receipt_sha256");
    let receipt = hex_digest(&canonical_bytes(&value)?);
    value
        .as_object_mut()
        .expect("stored ledger object")
        .insert("receipt_sha256".into(), Value::String(receipt));
    let bytes = canonical_bytes(&value)?;
    let encoded: Stored = serde_json::from_value(value)
        .map_err(|error| format_error(format!("cannot reparse mode-transition ledger: {error}")))?;
    Ok((encoded, bytes))
}

fn decode(bytes: &[u8]) -> Result<Stored> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!(
            "the mode-transition ledger is invalid JSON: {error}"
        ))
    })?;
    if canonical_bytes(&value)? != bytes {
        return Err(format_error(
            "the mode-transition ledger is not canonical JSON",
        ));
    }
    let mut body = value
        .as_object()
        .cloned()
        .ok_or_else(|| format_error("the mode-transition ledger is not one object"))?;
    let receipt = body
        .remove("receipt_sha256")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| format_error("the mode-transition ledger has no receipt"))?;
    require_sha(&receipt, "mode-transition ledger receipt")?;
    if receipt != hex_digest(&canonical_bytes(&Value::Object(body))?) {
        return Err(format_error(
            "the mode-transition ledger receipt is corrupt",
        ));
    }
    serde_json::from_value(value).map_err(|error| {
        format_error(format!(
            "the mode-transition ledger fields are invalid: {error}",
        ))
    })
}

fn canonical_bytes(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical(value.clone())).map_err(|error| {
        format_error(format!(
            "cannot encode canonical mode-transition JSON: {error}",
        ))
    })
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|left, right| left.0.cmp(&right.0));
            let mut ordered = Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileState {
    Absent,
    Present,
}

fn open_private_directory(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW);
    let directory = options.open(path).context(path.display())?;
    validate_directory_identity(path, &directory)?;
    Ok(directory)
}

fn validate_directory_identity(path: &Path, directory: &File) -> Result<()> {
    let named = fs::symlink_metadata(path).context(path.display())?;
    let opened = directory.metadata().context(path.display())?;
    #[cfg(unix)]
    if !named.file_type().is_dir()
        || named.file_type().is_symlink()
        || !opened.is_dir()
        || named.uid() != unsafe { libc::geteuid() }
        || opened.uid() != named.uid()
        || named.permissions().mode() & 0o7777 != 0o700
        || opened.permissions().mode() & 0o7777 != 0o700
        || named.dev() != opened.dev()
        || named.ino() != opened.ino()
    {
        return Err(refused(
            "the mode-transition run directory is not private and stable",
        ));
    }
    #[cfg(not(unix))]
    if !named.file_type().is_dir() || !opened.is_dir() {
        return Err(refused("the mode-transition run path is not a directory"));
    }
    Ok(())
}

fn open_lock(directory: &File) -> Result<File> {
    #[cfg(unix)]
    let (lock, created) = match openat_raw(
        directory,
        LOCK,
        libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        0o600,
    ) {
        Ok(descriptor) => {
            // SAFETY: `openat` returned a fresh descriptor owned here.
            let file = unsafe { File::from_raw_fd(descriptor) };
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .context(LOCK)?;
            (file, true)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            (open_private_at(directory, LOCK, true)?, false)
        }
        Err(error) => return Err(Error::from(error).context("create mode-transition lock")),
    };
    #[cfg(not(unix))]
    let (lock, created) = match create_private_at(directory, LOCK) {
        Ok(file) => (file, true),
        Err(_) => (open_private_at(directory, LOCK, true)?, false),
    };
    if created {
        lock.sync_all().context(LOCK)?;
        directory
            .sync_all()
            .context("mode-transition run directory")?;
    }
    validate_private_file_at(directory, LOCK, &lock, 0)?;
    match lock.try_lock() {
        Ok(()) => {
            validate_private_file_at(directory, LOCK, &lock, 0)?;
            Ok(lock)
        }
        Err(fs::TryLockError::WouldBlock) => Err(Error::new(
            Code::Locked,
            "another process holds the mode-transition ledger",
        )),
        Err(fs::TryLockError::Error(error)) => Err(Error::from(error).context(LOCK)),
    }
}

fn lock_identity_sha256(lock: &File) -> Result<String> {
    let metadata = lock.metadata().context(LOCK)?;
    #[cfg(unix)]
    let value = Value::Object(Map::from_iter([
        ("device".into(), Value::from(metadata.dev())),
        ("inode".into(), Value::from(metadata.ino())),
    ]));
    #[cfg(not(unix))]
    let value = Value::String("platform-lock-identity".into());
    Ok(hex_digest(&canonical_bytes(&value)?))
}

fn create_private_at(directory: &File, name: &str) -> Result<File> {
    #[cfg(unix)]
    {
        let descriptor = openat(
            directory,
            name,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600,
        )?;
        // SAFETY: `openat` returned a fresh descriptor owned here.
        let file = unsafe { File::from_raw_fd(descriptor) };
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .context(name)?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        options.open(name).context(name)
    }
}

fn open_private_at(directory: &File, name: &str, write: bool) -> Result<File> {
    #[cfg(unix)]
    {
        let flags = if write { libc::O_RDWR } else { libc::O_RDONLY };
        let descriptor = openat(
            directory,
            name,
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0,
        )?;
        // SAFETY: `openat` returned a fresh descriptor owned here.
        Ok(unsafe { File::from_raw_fd(descriptor) })
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        let mut options = OpenOptions::new();
        options.read(true).write(write);
        options.open(name).context(name)
    }
}

#[cfg(unix)]
fn openat(directory: &File, name: &str, flags: libc::c_int, mode: libc::mode_t) -> Result<i32> {
    openat_raw(directory, name, flags, mode)
        .map_err(|error| Error::from(error).context("open ledger member"))
}

#[cfg(unix)]
fn openat_raw(
    directory: &File,
    name: &str,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> std::io::Result<i32> {
    let name = CString::new(name)
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "a ledger name contains NUL"))?;
    // SAFETY: `name` is NUL-terminated and `directory` remains open.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags,
            mode as libc::c_uint,
        )
    };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(descriptor)
}

fn file_state_at(directory: &File, name: &str) -> Result<FileState> {
    #[cfg(unix)]
    {
        match openat_raw(
            directory,
            name,
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0,
        ) {
            Ok(descriptor) => {
                // SAFETY: `openat` returned a fresh descriptor owned here.
                let file = unsafe { File::from_raw_fd(descriptor) };
                let length = file.metadata().context(name)?.len();
                validate_private_file_at(directory, name, &file, length)?;
                Ok(FileState::Present)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(FileState::Absent),
            Err(error) => Err(Error::from(error).context("open ledger member")),
        }
    }
    #[cfg(not(unix))]
    match open_private_at(directory, name, false) {
        Ok(file) => {
            let length = file.metadata().context(name)?.len();
            validate_private_file_at(directory, name, &file, length)?;
            Ok(FileState::Present)
        }
        Err(_) => Ok(FileState::Absent),
    }
}

fn validate_private_file_at(
    directory: &File,
    name: &str,
    file: &File,
    expected_len: u64,
) -> Result<()> {
    let opened = file.metadata().context(name)?;
    #[cfg(unix)]
    {
        let named = stat_at(directory, name)?;
        if !opened.is_file()
            || opened.uid() != unsafe { libc::geteuid() }
            || opened.permissions().mode() & 0o7777 != 0o600
            || opened.nlink() != 1
            || opened.len() != expected_len
            || (named.st_mode & libc::S_IFMT) != libc::S_IFREG
            || named.st_uid != opened.uid()
            || (named.st_mode & 0o7777) != 0o600
            || named.st_nlink != 1
            || named.st_size < 0
            || named.st_size as u64 != expected_len
            || named.st_dev as u64 != opened.dev()
            || named.st_ino as u64 != opened.ino()
        {
            return Err(refused(
                "a mode-transition state file is not private and stable",
            ));
        }
    }
    #[cfg(not(unix))]
    if !opened.is_file() || opened.len() != expected_len {
        return Err(refused("a mode-transition state file is not regular"));
    }
    Ok(())
}

#[cfg(unix)]
fn stat_at(directory: &File, name: &str) -> Result<libc::stat> {
    let name = CString::new(name).map_err(|_| format_error("a ledger name contains NUL"))?;
    // SAFETY: zero is a valid initial representation for `stat`, and pointers
    // remain live for the call.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(Error::from(std::io::Error::last_os_error()).context("inspect ledger member"));
    }
    Ok(stat)
}

fn read_bounded_at(directory: &File, name: &str) -> Result<Vec<u8>> {
    read_bounded_at_with(directory, name, || {})
}

fn read_bounded_at_with(
    directory: &File,
    name: &str,
    after_open: impl FnOnce(),
) -> Result<Vec<u8>> {
    let mut file = open_private_at(directory, name, false)?;
    let length = file.metadata().context(name)?.len();
    if length == 0 || length > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the mode-transition ledger has an invalid size",
        ));
    }
    validate_private_file_at(directory, name, &file, length)?;
    after_open();
    let mut bytes = Vec::with_capacity(length as usize);
    (&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(name)?;
    if bytes.len() as u64 != length {
        return Err(refused(
            "the mode-transition ledger changed while it was read",
        ));
    }
    validate_private_file_at(directory, name, &file, length)?;
    Ok(bytes)
}

fn rename_at(directory: &File, from: &str, to: &str) -> Result<()> {
    #[cfg(unix)]
    {
        let from = CString::new(from).map_err(|_| format_error("a ledger name contains NUL"))?;
        let to = CString::new(to).map_err(|_| format_error("a ledger name contains NUL"))?;
        let result = unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                from.as_ptr(),
                directory.as_raw_fd(),
                to.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::from(std::io::Error::last_os_error())
                .context("publish mode-transition ledger"));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        fs::rename(from, to).context(to)
    }
}

fn unlink_at(directory: &File, name: &str) -> Result<()> {
    #[cfg(unix)]
    {
        let name = CString::new(name).map_err(|_| format_error("a ledger name contains NUL"))?;
        let result = unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
        if result != 0 {
            return Err(Error::from(std::io::Error::last_os_error())
                .context("remove mode-transition temporary"));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        fs::remove_file(name).context(name)
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::entry::{
        self, IosSessionEvidence, LinuxSessionEvidence, NativeSessionEvidence,
    };
    use crate::external_resize::journal::{
        ContentReceipt, LinuxRouteBinding, MemberReceipt, NativeInputsBinding,
        NativeMaterializationBinding, NativePublicKeyBinding, NativeRouteBinding, ProviderBinding,
        ReleaseBinding, RouteBinding, TargetBinding,
    };
    use crate::external_resize::run_discovery::{self, RunPurpose};
    #[cfg(unix)]
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use tempfile::TempDir;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const BOOT: &str = "12345678-1234-4234-8234-123456789abc";

    fn content(name: &str, digest: &str) -> ContentReceipt {
        ContentReceipt {
            url: format!("https://example.test/{name}"),
            bytes: 1,
            sha256: digest.into(),
        }
    }

    fn member(path: &str, mode: u32, digest: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1,
            mode,
            sha256: digest.into(),
        }
    }

    fn public_key(comment: &str, digest: &str) -> NativePublicKeyBinding {
        NativePublicKeyBinding {
            algorithm: "ssh-ed25519".into(),
            bytes: 106,
            sha256: digest.into(),
            blob_sha256: digest.into(),
            comment: comment.into(),
        }
    }

    fn target() -> TargetBinding {
        TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0xaaaabbbbccc".into(),
            capacity_bytes: 64_000_000_000,
        }
    }

    fn binding(run_id: &str) -> RunBinding {
        RunBinding {
            board_data: super::super::journal::test_board_data_binding(),
            run_id: run_id.into(),
            target: target(),
            release: ReleaseBinding {
                index_sha256: A.into(),
                archive_sha256: B.into(),
                manifest_sha256: C.into(),
                source_revision: "1111111111111111111111111111111111111111".into(),
                driver_revision: "2222222222222222222222222222222222222222".into(),
                orchard_recovery_revision: "3333333333333333333333333333333333333333".into(),
                storage_fence_sha256: D.into(),
            },
            routes: RouteBinding {
                native: NativeRouteBinding {
                    name: "p105-resize-native".into(),
                    provider: ProviderBinding {
                        repository: "shaynelegault/resize-hfs".into(),
                        revision: "4444444444444444444444444444444444444444".into(),
                        index: content("native-index.json", A),
                        archive: content("native.tar.gz", B),
                        manifest_sha256: C.into(),
                        materializer: member("bin/materialize-native", 0o755, A),
                        recipe: member("recipe/p105-13G36.json", 0o644, B),
                    },
                    launch_contract_sha256: D.into(),
                    materialization: NativeMaterializationBinding {
                        request: member("materialize-request.json", 0o600, C),
                        manifest: member("MANIFEST.json", 0o600, D),
                        client_public: public_key("orchard-p105-client-123456", A),
                        host_public: public_key("orchard-p105-host-123456", B),
                    },
                    launcher: member("bin/launch-native", 0o755, C),
                    host_key: member("etc/ssh/ssh_host_ed25519_key.pub", 0o644, D),
                    inputs: NativeInputsBinding {
                        ios_kloader: member("inputs/kloader", 0o755, A),
                        ibss_raw: member("inputs/iBSS.raw", 0o644, B),
                        ibec_raw: member("inputs/iBEC.raw", 0o644, C),
                        ramdisk: member("inputs/ramdisk.dmg", 0o600, D),
                        devicetree_img3: member("inputs/DeviceTree.img3", 0o644, A),
                        kernelcache_img3: member("inputs/kernelcache.img3", 0o644, B),
                        recovery_marker: member("inputs/recovery-marker.json", 0o644, C),
                    },
                    boot_payload_sha256: A.into(),
                },
                linux: LinuxRouteBinding {
                    name: "p105-resize-linux".into(),
                    orchard_repository: "OrchardLinux/orchard".into(),
                    orchard_revision: "5555555555555555555555555555555555555555".into(),
                    index: content("index.toml", A),
                    release: content("release.toml", B),
                    platform_layer: content("platform.tar.gz", C),
                    install_tools: content("install-tools.tar.gz", D),
                    m1n1: content("m1n1-armv7.macho", A),
                    m1n1_revision: "6666666666666666666666666666666666666666".into(),
                    m1n1_source_key: B.into(),
                    devicetree: member("boot/p105.dtb", 0o644, C),
                    storage_fence: member("install/storage-fence", 0o755, D),
                    authorized_keys: member("install/authorized_keys", 0o600, A),
                    authorized_key_blob_sha256: B.into(),
                    boot_payload_sha256: D.into(),
                },
            },
        }
    }

    fn native_proof(binding: &RunBinding, digest: &str) -> ProvedIdentity {
        entry::native_identity(
            binding,
            &NativeSessionEvidence {
                run_id: binding.run_id.clone(),
                endpoint_udid: "af73dd5a34c97619915b3befa86654b54b97b1be".into(),
                boot_payload_sha256: binding.routes.native.boot_payload_sha256.clone(),
                dispatcher_receipt_sha256: digest.into(),
                entry_handoff_ledger_receipt_sha256: C.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: D.into(),
            },
        )
        .unwrap()
    }

    fn linux_proof(binding: &RunBinding, boot_id: &str, digest: &str) -> ProvedIdentity {
        entry::linux_identity(
            binding,
            &LinuxSessionEvidence {
                boot_id: boot_id.into(),
                receiver_protocol: 1,
                receiver_board: "p105ap".into(),
                receiver_ecid: "aaaabbbbccc".into(),
                usb_location: "0x2110000".into(),
                ssh_alias: format!("orchard-resize-linux-aaaabbbbccc-{}", boot_id.replace('-', "")),
                interface: "en9".into(),
                retained_boot_payload_sha256: binding.routes.linux.boot_payload_sha256.clone(),
                boot_payload_sha256: digest.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
                known_hosts_sha256: D.into(),
            },
        )
        .unwrap()
    }

    fn ios_proof(binding: &RunBinding, digest: &str) -> ProvedIdentity {
        entry::ios_identity(
            binding,
            &IosSessionEvidence {
                udid: "af73dd5a34c97619915b3befa86654b54b97b1be".into(),
                ecid: binding.target.ecid.clone(),
                hardware_model: binding.target.hardware_model.clone(),
                product: binding.target.product.clone(),
                ios_build: binding.target.ios_build.clone(),
                identity_source: "IODeviceTree:/chosen".into(),
                usb_location: "0x2110000".into(),
                identity_receipt_sha256: D.into(),
                provider_worker_sha256: A.into(),
                alias: "orchard-resize-ios-aaaabbbbccc".into(),
                known_hosts_sha256: C.into(),
                ssh_config_sha256: digest.into(),
                host_key_blob_sha256: B.into(),
            },
        )
        .unwrap()
    }

    fn setup() -> (TempDir, RunLease, RunBinding) {
        let temporary = tempfile::tempdir().unwrap();
        let lease = run_discovery::open_or_create(
            temporary.path(),
            &target(),
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        let binding = binding(lease.run_id());
        (temporary, lease, binding)
    }

    fn reopen(temporary: &TempDir) -> RunLease {
        run_discovery::open_or_create(temporary.path(), &target(), RunPurpose::InstallAndQualify)
            .unwrap()
    }

    fn begin_first(store: &mut Store<'_>, binding: &RunBinding) -> (TransitionHandle, String) {
        let source = native_proof(binding, B);
        match store
            .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C)
            .unwrap()
        {
            BeginDisposition::Dispatch {
                handle,
                ledger_receipt_sha256,
            } => (handle, ledger_receipt_sha256),
            other => panic!("unexpected begin result: {other:?}"),
        }
    }

    fn complete(
        store: &mut Store<'_>,
        edge: Edge,
        source: &ProvedIdentity,
        boot: &str,
        request: &str,
        destination: &ProvedIdentity,
    ) {
        let handle = match store.begin(edge, source, boot, request).unwrap() {
            BeginDisposition::Dispatch { handle, .. } => handle,
            other => panic!("unexpected begin result: {other:?}"),
        };
        assert!(matches!(
            store
                .observe(
                    handle,
                    ObservedEndpoint::Ios {
                        proof: destination,
                    },
                )
                .unwrap(),
            ObservationDisposition::Completed { .. }
        ));
    }

    fn rewrite_ledger(lease: &RunLease, mutate: impl FnOnce(&mut Value)) {
        let path = lease.directory().join(LEDGER);
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        mutate(&mut value);
        value.as_object_mut().unwrap().remove("receipt_sha256");
        let receipt = hex_digest(&canonical_bytes(&value).unwrap());
        value
            .as_object_mut()
            .unwrap()
            .insert("receipt_sha256".into(), Value::String(receipt));
        let bytes = canonical_bytes(&value).unwrap();
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    fn durable_intent_is_dispatched_once_across_reopen() {
        let (temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let source = native_proof(&binding, B);
        let (_handle, receipt) = begin_first(&mut store, &binding);
        assert_eq!(receipt, store.receipt_sha256());
        assert!(matches!(
            store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C,)
                .unwrap(),
            BeginDisposition::ObserveOnly { .. }
        ));
        drop(store);
        drop(lease);
        let lease = reopen(&temporary);
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        assert!(matches!(
            store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C,)
                .unwrap(),
            BeginDisposition::ObserveOnly { .. }
        ));
    }

    #[test]
    fn an_older_valid_ledger_cannot_restore_dispatch_permission() {
        let (temporary, lease, binding) = setup();
        let ledger = lease.directory().join(LEDGER);
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let initial = fs::read(&ledger).unwrap();
        begin_first(&mut store, &binding);
        drop(store);
        drop(lease);

        let lease = reopen(&temporary);
        let replacement = lease.directory().join("rolled-back-ledger");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&replacement)
            .unwrap();
        file.write_all(&initial).unwrap();
        file.sync_all().unwrap();
        fs::rename(&replacement, &ledger).unwrap();
        File::open(lease.directory()).unwrap().sync_all().unwrap();

        assert_eq!(
            Store::open_or_create(&lease, &binding).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn exact_ios_observation_completes_all_three_edges_in_order() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let native = native_proof(&binding, B);
        let first_ios = ios_proof(&binding, D);
        complete(
            &mut store,
            Edge::NativeToLinuxPreflight,
            &native,
            BOOT,
            C,
            &first_ios,
        );
        let linux_preflight_boot = "22345678-1234-4234-8234-123456789abc";
        let linux_preflight = linux_proof(&binding, linux_preflight_boot, C);
        let second_ios = ios_proof(&binding, A);
        complete(
            &mut store,
            Edge::LinuxPreflightToLinuxApply,
            &linux_preflight,
            linux_preflight_boot,
            D,
            &second_ios,
        );
        let linux_apply_boot = "32345678-1234-4234-8234-123456789abc";
        let linux_apply = linux_proof(&binding, linux_apply_boot, D);
        let final_ios = ios_proof(&binding, B);
        complete(
            &mut store,
            Edge::LinuxApplyToIosVerify,
            &linux_apply,
            linux_apply_boot,
            A,
            &final_ios,
        );
        assert_eq!(store.stored.records.len(), 3);
        assert!(store.stored.records.iter().all(TransitionRecord::completed));
        let expected = final_ios.binding().clone();
        assert!(matches!(
            store
                .begin(
                    Edge::LinuxApplyToIosVerify,
                    &linux_apply,
                    linux_apply_boot,
                    A,
                )
                .unwrap(),
            BeginDisposition::Completed { ios_identity, .. } if ios_identity == expected
        ));
    }

    #[test]
    fn completed_identity_is_reproved_idempotently_after_reopen() {
        let (temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let source = native_proof(&binding, B);
        let (handle, _) = begin_first(&mut store, &binding);
        let ios = ios_proof(&binding, D);
        let expected = ios.binding().clone();
        store
            .observe(
                handle,
                ObservedEndpoint::Ios {
                    proof: &ios,
                },
            )
            .unwrap();
        drop(store);
        drop(lease);

        let lease = reopen(&temporary);
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let handle = match store
            .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C)
            .unwrap()
        {
            BeginDisposition::Completed {
                handle,
                ios_identity,
                ..
            } => {
                assert_eq!(ios_identity, expected);
                handle
            }
            other => panic!("unexpected completed transition: {other:?}"),
        };
        assert!(matches!(
            store
                .observe(handle, ObservedEndpoint::Ios { proof: &ios },)
                .unwrap(),
            ObservationDisposition::Completed { .. }
        ));
    }

    #[test]
    fn out_of_order_edge_and_changed_request_are_refused() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let linux = linux_proof(&binding, BOOT, B);
        assert_eq!(
            store
                .begin(
                    Edge::LinuxPreflightToLinuxApply,
                    &linux,
                    BOOT,
                    C,
                )
                .unwrap_err()
                .code,
            Code::Refused
        );
        let exact = native_proof(&binding, B);
        begin_first(&mut store, &binding);
        let changed = native_proof(&binding, C);
        assert_eq!(
            store
                .begin(Edge::NativeToLinuxPreflight, &changed, BOOT, C)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert_eq!(
            store
                .begin(
                    Edge::NativeToLinuxPreflight,
                    &exact,
                    "22345678-1234-4234-8234-123456789abc",
                    C,
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert_eq!(
            store
                .begin(Edge::NativeToLinuxPreflight, &exact, BOOT, D)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn proved_identity_roles_are_enforced_for_every_boundary() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let native = native_proof(&binding, B);
        let linux = linux_proof(&binding, BOOT, C);
        let ios = ios_proof(&binding, D);

        assert_eq!(
            store
                .begin(Edge::NativeToLinuxPreflight, &linux, BOOT, C)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        let handle = match store
            .begin(Edge::NativeToLinuxPreflight, &native, BOOT, C)
            .unwrap()
        {
            BeginDisposition::Dispatch { handle, .. } => handle,
            other => panic!("unexpected begin result: {other:?}"),
        };
        assert_eq!(
            store
                .observe(handle, ObservedEndpoint::Ios { proof: &native })
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert_eq!(
            store
                .observe(
                    handle,
                    ObservedEndpoint::SourceRecovery {
                        proof: &ios,
                        boot_id: BOOT,
                    },
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        store
            .observe(handle, ObservedEndpoint::Ios { proof: &ios })
            .unwrap();

        assert_eq!(
            store
                .begin(Edge::LinuxPreflightToLinuxApply, &native, BOOT, D)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert_eq!(
            store
                .begin(
                    Edge::LinuxPreflightToLinuxApply,
                    &linux,
                    "22345678-1234-4234-8234-123456789abc",
                    D,
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn exact_source_recovery_becomes_durable_inspection() {
        let (temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let source = native_proof(&binding, B);
        let (handle, _) = begin_first(&mut store, &binding);
        assert!(matches!(
            store
                .observe(
                    handle,
                    ObservedEndpoint::SourceRecovery {
                        proof: &source,
                        boot_id: BOOT,
                    },
                )
                .unwrap(),
            ObservationDisposition::InspectionRequired { .. }
        ));
        drop(store);
        drop(lease);
        let lease = reopen(&temporary);
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        assert!(matches!(
            store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C,)
                .unwrap(),
            BeginDisposition::InspectionRequired { .. }
        ));
    }

    #[test]
    fn fresh_or_swapped_recovery_boot_cannot_satisfy_intent() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let source = native_proof(&binding, B);
        let changed = native_proof(&binding, C);
        let (handle, _) = begin_first(&mut store, &binding);
        assert_eq!(
            store
                .observe(
                    handle,
                    ObservedEndpoint::SourceRecovery {
                        proof: &changed,
                        boot_id: BOOT,
                    },
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert_eq!(
            store
                .observe(
                    handle,
                    ObservedEndpoint::SourceRecovery {
                        proof: &source,
                        boot_id: "22345678-1234-4234-8234-123456789abc",
                    },
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert!(matches!(
            store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C,)
                .unwrap(),
            BeginDisposition::ObserveOnly { .. }
        ));
    }

    #[test]
    fn resumed_run_cannot_recreate_a_missing_ledger() {
        let (temporary, mut lease, binding) = setup();
        // Preparation has returned transport authority. A later missing
        // ledger is no longer the harmless pre-initialization crash window.
        lease.commit_native_dispatch_initialization().unwrap();
        drop(lease);
        let lease = reopen(&temporary);
        assert_eq!(
            Store::open_or_create(&lease, &binding).unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn public_preparation_can_restart_before_the_mode_ledger_exists() {
        let (temporary, lease, binding) = setup();
        drop(lease);
        let lease = reopen(&temporary);
        assert!(lease.preparing());
        let store = Store::open_or_create(&lease, &binding).unwrap();
        assert!(store.stored.records.is_empty());
    }

    #[test]
    fn changed_run_binding_is_rejected_on_reopen() {
        let (_temporary, lease, binding) = setup();
        let store = Store::open_or_create(&lease, &binding).unwrap();
        drop(store);
        let mut changed = binding.clone();
        changed.routes.native.boot_payload_sha256 = B.into();
        assert_eq!(
            Store::open_or_create(&lease, &changed).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn swapped_destination_and_source_identity_fail_closed() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        begin_first(&mut store, &binding);
        drop(store);
        rewrite_ledger(&lease, |value| {
            value["records"][0]["destination_operation"] = Value::String("ios-verify".into());
        });
        assert_eq!(
            Store::open_or_create(&lease, &binding).unwrap_err().code,
            Code::DeviceChanged
        );

        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        begin_first(&mut store, &binding);
        drop(store);
        rewrite_ledger(&lease, |value| {
            value["records"][0]["source_identity"]["session_sha256"] = Value::String(C.into());
        });
        assert_eq!(
            Store::open_or_create(&lease, &binding).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    #[cfg(unix)]
    fn hardlink_symlink_and_wrong_mode_are_rejected() {
        let (_temporary, lease, binding) = setup();
        let store = Store::open_or_create(&lease, &binding).unwrap();
        let ledger = lease.directory().join(LEDGER);
        let hardlink = lease.directory().join("ledger-hardlink");
        drop(store);
        fs::hard_link(&ledger, &hardlink).unwrap();
        assert!(Store::open_or_create(&lease, &binding).is_err());
        fs::remove_file(&hardlink).unwrap();

        fs::set_permissions(&ledger, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Store::open_or_create(&lease, &binding).is_err());
        fs::set_permissions(&ledger, fs::Permissions::from_mode(0o600)).unwrap();

        let real = lease.directory().join("real-ledger");
        fs::rename(&ledger, &real).unwrap();
        symlink(&real, &ledger).unwrap();
        assert!(Store::open_or_create(&lease, &binding).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn post_open_replacement_is_detected() {
        let (_temporary, lease, binding) = setup();
        let store = Store::open_or_create(&lease, &binding).unwrap();
        let bytes = read_bounded_at(&store.directory, LEDGER).unwrap();
        let replacement = lease.directory().join("replacement");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&replacement)
            .unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
        let result = read_bounded_at_with(&store.directory, LEDGER, || {
            fs::rename(&replacement, lease.directory().join(LEDGER)).unwrap();
        });
        assert_eq!(result.unwrap_err().code, Code::Refused);
    }

    #[test]
    #[cfg(unix)]
    fn replaced_run_directory_is_detected_before_state_change() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let source = native_proof(&binding, B);
        let moved = lease.directory().with_extension("moved");
        fs::rename(lease.directory(), &moved).unwrap();
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(lease.directory()).unwrap();
        assert_eq!(
            store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C,)
                .unwrap_err()
                .code,
            Code::Refused
        );
    }

    #[test]
    #[cfg(unix)]
    fn replaced_named_lock_cannot_create_concurrent_authority() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let lock = lease.directory().join(LOCK);
        let old = lease.directory().join("old-mode-transition-lock");
        fs::rename(&lock, &old).unwrap();
        let replacement = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock)
            .unwrap();
        replacement.sync_all().unwrap();
        File::open(lease.directory()).unwrap().sync_all().unwrap();

        assert_eq!(
            Store::open_or_create(&lease, &binding).unwrap_err().code,
            Code::DeviceChanged
        );
        assert_eq!(
            store.record(Edge::NativeToLinuxPreflight).unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    #[cfg(unix)]
    fn explicit_unlock_releases_duplicated_lock_description() {
        let (_temporary, lease, binding) = setup();
        let store = Store::open_or_create(&lease, &binding).unwrap();
        let descriptor = unsafe { libc::dup(store.lock.as_raw_fd()) };
        assert!(descriptor >= 0);
        // SAFETY: `dup` returned a fresh descriptor owned by this File.
        let inherited = unsafe { File::from_raw_fd(descriptor) };
        assert_eq!(
            Store::open_or_create(&lease, &binding).unwrap_err().code,
            Code::Locked
        );
        drop(store);
        let reopened = Store::open_or_create(&lease, &binding).unwrap();
        drop(reopened);
        drop(inherited);
    }

    #[test]
    #[cfg(unix)]
    fn intent_anchor_rejects_hardlink_mode_and_symlink_changes() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        begin_first(&mut store, &binding);
        drop(store);
        let anchor = lease.directory().join(anchor_name(0));
        let hardlink = lease.directory().join("intent-anchor-hardlink");
        fs::hard_link(&anchor, &hardlink).unwrap();
        assert!(Store::open_or_create(&lease, &binding).is_err());
        fs::remove_file(&hardlink).unwrap();

        fs::set_permissions(&anchor, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Store::open_or_create(&lease, &binding).is_err());
        fs::set_permissions(&anchor, fs::Permissions::from_mode(0o600)).unwrap();

        let real = lease.directory().join("real-intent-anchor");
        fs::rename(&anchor, &real).unwrap();
        symlink(&real, &anchor).unwrap();
        assert!(Store::open_or_create(&lease, &binding).is_err());
    }

    #[test]
    fn persistence_crash_prefixes_preserve_replay_safety() {
        for stage in [
            PersistStage::TempFsync,
            PersistStage::Rename,
            PersistStage::DirectoryFsync,
            PersistStage::Readback,
        ] {
            let (temporary, lease, binding) = setup();
            let mut store = Store::open_or_create(&lease, &binding).unwrap();
            let source = native_proof(&binding, B);
            store.fail_next_persist_at(stage);
            assert!(store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C,)
                .is_err());
            drop(store);
            drop(lease);
            let lease = reopen(&temporary);
            let mut store = Store::open_or_create(&lease, &binding).unwrap();
            let disposition = store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C)
                .unwrap();
            match stage {
                PersistStage::TempFsync => {
                    assert!(matches!(disposition, BeginDisposition::Dispatch { .. }))
                }
                PersistStage::Rename | PersistStage::DirectoryFsync | PersistStage::Readback => {
                    assert!(matches!(disposition, BeginDisposition::ObserveOnly { .. }))
                }
                _ => unreachable!("the loop contains only ledger persistence stages"),
            }
        }
    }

    #[test]
    fn intent_anchor_crash_prefixes_never_restore_dispatch() {
        for stage in [
            PersistStage::AnchorTempFsync,
            PersistStage::AnchorRename,
            PersistStage::AnchorDirectoryFsync,
            PersistStage::AnchorReadback,
        ] {
            let (temporary, lease, binding) = setup();
            let mut store = Store::open_or_create(&lease, &binding).unwrap();
            let source = native_proof(&binding, B);
            store.fail_next_persist_at(stage);
            assert!(store
                .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C)
                .is_err());
            drop(store);
            drop(lease);

            let lease = reopen(&temporary);
            let mut store = Store::open_or_create(&lease, &binding).unwrap();
            assert!(matches!(
                store
                    .begin(Edge::NativeToLinuxPreflight, &source, BOOT, C)
                    .unwrap(),
                BeginDisposition::ObserveOnly { .. }
            ));
        }
    }

    #[test]
    fn malformed_identity_and_boot_fields_stop_before_intent() {
        let (_temporary, lease, binding) = setup();
        let mut store = Store::open_or_create(&lease, &binding).unwrap();
        let ios = ios_proof(&binding, B);
        let source = native_proof(&binding, B);
        assert!(store
            .begin(Edge::NativeToLinuxPreflight, &ios, BOOT, C,)
            .is_err());
        assert!(store
            .begin(
                Edge::NativeToLinuxPreflight,
                &source,
                "not-a-boot-id",
                C,
            )
            .is_err());
        assert!(store
            .begin(
                Edge::NativeToLinuxPreflight,
                &source,
                BOOT,
                "BAD",
            )
            .is_err());
        assert!(store.stored.records.is_empty());
    }
}
