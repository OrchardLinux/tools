//! Durable evidence for the mode transitions which happen before a resize
//! driver request can be dispatched.
//!
//! The resize journal starts an operation after [`super::coordinator::Backend::enter`]
//! has returned a proved transport. Entering kDFU and starting either recovery
//! system already sends one-shot device commands. This ledger records those
//! calls before dispatch so a host crash cannot silently repeat one.

use super::journal::{
    canonical_ecid, IdentityBinding, MemberReceipt, Operation, RunBinding, TargetBinding,
};
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const KIND: &str = "orchard.external-resize-entry-ledger.v2";
const SCHEMA: u32 = 2;
const LEDGER: &str = "entry-ledger.json";
const LOCK: &str = "entry-ledger.lock";
const MAX_BYTES: u64 = 128 << 10;
const NATIVE_PAYLOAD_ROLE: &str = "native-recovery-ibec";
const NATIVE_EXEC_MARKER: &str = "ORCHARD P105 NATIVE IBEC EXEC 1";
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryRoute {
    Ios,
    Native,
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryState {
    Preparing,
    HandoffRequired,
    Ready,
    InspectionRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallState {
    Dispatching,
    Observed,
    InspectionRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryAction {
    KloaderIbec,
    KloaderIbss,
    StartLinuxRecovery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallRecord {
    pub action: EntryAction,
    pub request_sha256: String,
    pub calls: u32,
    pub state: CallState,
    pub evidence_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryRecord {
    pub operation: Operation,
    pub route: EntryRoute,
    pub boot_payload_sha256: Option<String>,
    pub state: EntryState,
    pub calls: Vec<CallRecord>,
    pub handoff_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_observation: Option<NativeRecoveryObservation>,
    pub inspection_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_evidence: Option<IdentityEvidence>,
    pub identity: Option<IdentityBinding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryHandle {
    pub operation: Operation,
    pub route: EntryRoute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallDisposition {
    Dispatch,
    AlreadyObserved { evidence_sha256: String },
    InspectionRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    kind: String,
    schema: u32,
    binding_sha256: String,
    entries: Vec<EntryRecord>,
    receipt_sha256: String,
}

/// Holds the route-entry lock for one resize run.
pub struct Store {
    directory: PathBuf,
    _lock: File,
    binding: RunBinding,
    stored: Stored,
    poisoned: bool,
    #[cfg(test)]
    persist_failure: Option<PersistStage>,
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistStage {
    TempFsync,
    Rename,
    DirectoryFsync,
    Readback,
}

impl Store {
    /// Opens or creates the ledger beside `journal.json` in an existing private
    /// run directory. A call which was dispatching when the host stopped is
    /// changed durably to inspection-required before this function returns.
    pub fn open_or_create(directory: &Path, binding: &RunBinding) -> Result<Store> {
        validate_directory(directory)?;
        let lock = open_lock(directory)?;
        let binding_sha256 = binding_sha256(binding)?;
        let path = directory.join(LEDGER);
        let mut store = match fs::symlink_metadata(&path) {
            Ok(_) => {
                let stored = decode(&read_bounded(&path)?)?;
                if stored.binding_sha256 != binding_sha256 {
                    return Err(Error::new(
                        Code::DeviceChanged,
                        "the route-entry ledger belongs to another resize run",
                    ));
                }
                Store {
                    directory: directory.to_owned(),
                    _lock: lock,
                    binding: binding.clone(),
                    stored,
                    poisoned: false,
                    #[cfg(test)]
                    persist_failure: None,
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let stored = Stored {
                    kind: KIND.into(),
                    schema: SCHEMA,
                    binding_sha256,
                    entries: Vec::new(),
                    receipt_sha256: String::new(),
                };
                Store {
                    directory: directory.to_owned(),
                    _lock: lock,
                    binding: binding.clone(),
                    stored,
                    poisoned: false,
                    #[cfg(test)]
                    persist_failure: None,
                }
            }
            Err(error) => return Err(Error::from(error).context(path.display())),
        };
        let mut interrupted = false;
        for entry in &mut store.stored.entries {
            for call in &mut entry.calls {
                if call.state == CallState::Dispatching {
                    call.state = CallState::InspectionRequired;
                    entry.state = EntryState::InspectionRequired;
                    interrupted = true;
                }
            }
        }
        if !path.exists() || interrupted {
            store.persist()?;
        } else {
            validate_stored(&store.stored, binding)?;
        }
        Ok(store)
    }

    pub fn binding_sha256(&self) -> &str {
        &self.stored.binding_sha256
    }

    pub fn receipt_sha256(&self) -> &str {
        &self.stored.receipt_sha256
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn run_binding(&self) -> &RunBinding {
        &self.binding
    }

    /// Returns the one durable entry record for an operation, creating its
    /// preparation record when this run has never entered that environment.
    pub fn start(&mut self, operation: Operation) -> Result<EntryHandle> {
        self.require_usable()?;
        let route = route_for(operation);
        if let Some(existing) = self
            .stored
            .entries
            .iter()
            .find(|entry| entry.operation == operation)
        {
            if existing.route != route {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the retained entry record names another recovery route",
                ));
            }
            return Ok(EntryHandle { operation, route });
        }
        let boot_payload_sha256 = match route {
            EntryRoute::Ios => None,
            EntryRoute::Native => Some(self.binding.routes.native.boot_payload_sha256.clone()),
            EntryRoute::Linux => Some(self.binding.routes.linux.boot_payload_sha256.clone()),
        };
        if let Some(digest) = &boot_payload_sha256 {
            require_sha(digest, "route boot payload")?;
        }
        self.stored.entries.push(EntryRecord {
            operation,
            route,
            boot_payload_sha256,
            state: EntryState::Preparing,
            calls: Vec::new(),
            handoff_sha256: None,
            recovery_observation: None,
            inspection_sha256: None,
            identity_evidence: None,
            identity: None,
        });
        self.persist()?;
        Ok(EntryHandle { operation, route })
    }

    pub fn record(&self, handle: EntryHandle) -> Result<&EntryRecord> {
        self.entry(handle)
    }

    /// Binds the exact recovery USB identity seen after the required cable
    /// reconnect. This keeps the entry at HandoffRequired while making the
    /// observation durable before the native dispatcher receives transport
    /// authority.
    pub fn observe_native_recovery(
        &mut self,
        handle: EntryHandle,
        observation: NativeRecoveryObservation,
    ) -> Result<()> {
        self.require_usable()?;
        if handle.operation != Operation::NativeProve || handle.route != EntryRoute::Native {
            return Err(refused(
                "the recovery observation is not for the native entry",
            ));
        }
        let existing = {
            let entry = self.entry(handle)?;
            if entry.state != EntryState::HandoffRequired || entry.handoff_sha256.is_none() {
                return Err(refused(
                    "the direct iBEC handoff is not waiting for recovery observation",
                ));
            }
            entry.recovery_observation.clone()
        };
        if let Err(error) = validate_native_recovery(&self.binding, &observation) {
            let receipt = recovery_inspection_sha256(&observation, "target-mismatch")?;
            self.inspection_required(handle, &receipt)?;
            return Err(error);
        }
        match existing {
            Some(existing) if existing == observation => return Ok(()),
            Some(_) => {
                let receipt = recovery_inspection_sha256(&observation, "identity-changed")?;
                self.inspection_required(handle, &receipt)?;
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the observed native recovery identity changed",
                ));
            }
            None => {}
        }
        let entry = self.entry_mut(handle)?;
        if entry.state != EntryState::HandoffRequired || entry.handoff_sha256.is_none() {
            return Err(refused(
                "the direct iBEC handoff is not waiting for recovery observation",
            ));
        }
        entry.recovery_observation = Some(observation);
        self.persist()
    }

    /// Seals the direct native iBEC handoff after rechecking every retained
    /// ledger link against the immutable run binding. Callers receive no
    /// constructor and cannot substitute digest fields.
    pub fn native_handoff(&self, handle: EntryHandle) -> Result<HandoffReceipt> {
        self.require_usable()?;
        if handle.operation != Operation::NativeProve || handle.route != EntryRoute::Native {
            return Err(refused(
                "the requested handoff is not the native recovery entry",
            ));
        }
        let request = native_kloader_request(&self.binding)?;
        if self.binding.routes.native.boot_payload_sha256
            != super::journal::native_boot_payload_sha256(&self.binding)?
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the native entry boot payload differs from its bound route receipts",
            ));
        }
        let entry = self.entry(handle)?;
        let recovery = entry
            .recovery_observation
            .as_ref()
            .ok_or_else(|| refused("the native recovery identity has not been observed"))?;
        validate_native_recovery(&self.binding, recovery)?;
        let entry_ledger_receipt_sha256 = match (&entry.state, &entry.identity_evidence) {
            (EntryState::HandoffRequired, None) => self.stored.receipt_sha256.clone(),
            (EntryState::Ready, Some(IdentityEvidence::Native(evidence))) => {
                require_sha(
                    &evidence.entry_handoff_ledger_receipt_sha256,
                    "native entry handoff ledger receipt",
                )?;
                evidence.entry_handoff_ledger_receipt_sha256.clone()
            }
            _ => return Err(refused("the native recovery handoff is not ready")),
        };
        if entry.route != EntryRoute::Native
            || entry.operation != Operation::NativeProve
            || entry.boot_payload_sha256.as_deref()
                != Some(self.binding.routes.native.boot_payload_sha256.as_str())
            || entry.calls.len() != 1
        {
            return Err(refused("the native recovery handoff is not ready"));
        }
        let call = &entry.calls[0];
        let transition_evidence_sha256 = call
            .evidence_sha256
            .as_deref()
            .ok_or_else(|| refused("the native kloader call has no observed evidence"))?;
        if call.action != EntryAction::KloaderIbec
            || call.calls != 1
            || call.state != CallState::Observed
            || call.request_sha256 != request.sha256
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the retained native kloader call differs from its bound request",
            ));
        }
        require_sha(
            transition_evidence_sha256,
            "native kloader transition evidence",
        )?;
        let handoff_sha256 = native_handoff_sha256(&request, transition_evidence_sha256)?;
        if entry.handoff_sha256.as_deref() != Some(handoff_sha256.as_str()) {
            return Err(Error::new(
                Code::DeviceChanged,
                "the retained native handoff digest is incorrect",
            ));
        }
        validate_stored(&self.stored, &self.binding)?;
        Ok(HandoffReceipt {
            launch_contract_sha256: self.binding.routes.native.launch_contract_sha256.clone(),
            boot_payload_sha256: self.binding.routes.native.boot_payload_sha256.clone(),
            entry_ledger_binding_sha256: self.stored.binding_sha256.clone(),
            entry_ledger_receipt_sha256,
            transition_request_sha256: request.sha256,
            transition_evidence_sha256: transition_evidence_sha256.into(),
            handoff_sha256,
            kloader: request.kloader,
            payload: request.payload,
            payload_role: NATIVE_PAYLOAD_ROLE,
            transition_calls: 1,
            recovery: recovery.clone(),
        })
    }

    /// Publishes a one-call intent before the caller touches the device.
    pub fn begin_call(
        &mut self,
        handle: EntryHandle,
        action: EntryAction,
        request_sha256: &str,
    ) -> Result<CallDisposition> {
        self.require_usable()?;
        require_sha(request_sha256, "entry call request")?;
        let entry = self.entry_mut(handle)?;
        require_action(entry, action)?;
        if entry.state == EntryState::InspectionRequired {
            return Ok(CallDisposition::InspectionRequired);
        }
        if entry.state == EntryState::Ready {
            return Err(refused("the recovery entry is already complete"));
        }
        if let Some(call) = entry.calls.iter().find(|call| call.action == action) {
            if call.request_sha256 != request_sha256 {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the retained entry call names another request",
                ));
            }
            return match call.state {
                CallState::Observed => Ok(CallDisposition::AlreadyObserved {
                    evidence_sha256: call
                        .evidence_sha256
                        .clone()
                        .expect("validated observed call"),
                }),
                CallState::Dispatching | CallState::InspectionRequired => {
                    Ok(CallDisposition::InspectionRequired)
                }
            };
        }
        entry.state = EntryState::Preparing;
        entry.handoff_sha256 = None;
        entry.recovery_observation = None;
        entry.inspection_sha256 = None;
        entry.calls.push(CallRecord {
            action,
            request_sha256: request_sha256.into(),
            calls: 1,
            state: CallState::Dispatching,
            evidence_sha256: None,
        });
        self.persist()?;
        Ok(CallDisposition::Dispatch)
    }

    /// Records the observation which resolves one dispatched device call.
    pub fn observe_call(
        &mut self,
        handle: EntryHandle,
        action: EntryAction,
        evidence_sha256: &str,
    ) -> Result<()> {
        self.require_usable()?;
        require_sha(evidence_sha256, "entry call evidence")?;
        let entry = self.entry_mut(handle)?;
        let call = entry
            .calls
            .iter_mut()
            .find(|call| call.action == action)
            .ok_or_else(|| refused("the entry call has no durable intent"))?;
        match call.state {
            CallState::Dispatching => {
                call.state = CallState::Observed;
                call.evidence_sha256 = Some(evidence_sha256.into());
                self.persist()
            }
            CallState::Observed if call.evidence_sha256.as_deref() == Some(evidence_sha256) => {
                Ok(())
            }
            CallState::Observed => Err(Error::new(
                Code::DeviceChanged,
                "the entry call observation changed",
            )),
            CallState::InspectionRequired => {
                Err(refused("the entry call outcome requires inspection"))
            }
        }
    }

    /// Reopens the safe prefix of an interrupted Linux kDFU call after its
    /// route-specific progress receipts and remote inventory have been
    /// authenticated. Explicit inspection evidence and every other action
    /// remain terminal.
    pub(crate) fn resume_interrupted_linux_kdfu(
        &mut self,
        handle: EntryHandle,
        request_sha256: &str,
    ) -> Result<()> {
        self.recover_interrupted_linux_kdfu(handle, request_sha256, None)
    }

    /// Completes an interrupted Linux kDFU call from its already durable
    /// target-observation receipt. This never grants another dispatch.
    pub(crate) fn observe_interrupted_linux_kdfu(
        &mut self,
        handle: EntryHandle,
        request_sha256: &str,
        evidence_sha256: &str,
    ) -> Result<()> {
        require_sha(evidence_sha256, "entry call evidence")?;
        self.recover_interrupted_linux_kdfu(handle, request_sha256, Some(evidence_sha256))
    }

    fn recover_interrupted_linux_kdfu(
        &mut self,
        handle: EntryHandle,
        request_sha256: &str,
        evidence_sha256: Option<&str>,
    ) -> Result<()> {
        self.require_usable()?;
        require_sha(request_sha256, "entry call request")?;
        if handle.route != EntryRoute::Linux {
            return Err(refused(
                "the interrupted call is not a Linux recovery entry",
            ));
        }
        let entry = self.entry_mut(handle)?;
        if entry.state != EntryState::InspectionRequired
            || entry.inspection_sha256.is_some()
            || entry.identity_evidence.is_some()
            || entry.identity.is_some()
        {
            return Err(refused(
                "the Linux kDFU call has explicit or completed evidence",
            ));
        }
        let call = entry
            .calls
            .iter_mut()
            .find(|call| call.action == EntryAction::KloaderIbss)
            .ok_or_else(|| refused("the Linux kDFU call has no durable intent"))?;
        if call.calls != 1
            || call.request_sha256 != request_sha256
            || call.state != CallState::InspectionRequired
            || call.evidence_sha256.is_some()
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the interrupted Linux kDFU intent changed",
            ));
        }
        match evidence_sha256 {
            Some(evidence) => {
                call.state = CallState::Observed;
                call.evidence_sha256 = Some(evidence.into());
            }
            None => {
                call.state = CallState::Dispatching;
                call.evidence_sha256 = None;
            }
        }
        entry.state = EntryState::Preparing;
        entry.handoff_sha256 = None;
        entry.recovery_observation = None;
        entry.inspection_sha256 = None;
        self.persist()
    }

    /// Marks a physical handoff whose evidence has already been written.
    pub fn handoff_required(&mut self, handle: EntryHandle, evidence_sha256: &str) -> Result<()> {
        self.require_usable()?;
        require_sha(evidence_sha256, "entry handoff evidence")?;
        let entry = self.entry_mut(handle)?;
        require_all_observed(entry)?;
        if entry.route == EntryRoute::Native {
            require_complete_inventory(entry)?;
        }
        match entry.state {
            EntryState::HandoffRequired
                if entry.handoff_sha256.as_deref() == Some(evidence_sha256) =>
            {
                return Ok(())
            }
            EntryState::HandoffRequired => {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the recovery handoff evidence changed",
                ))
            }
            EntryState::Ready => return Err(refused("the recovery entry is already complete")),
            EntryState::InspectionRequired => {
                return Err(refused("the recovery entry requires inspection"))
            }
            EntryState::Preparing => {}
        }
        entry.state = EntryState::HandoffRequired;
        entry.handoff_sha256 = Some(evidence_sha256.into());
        entry.recovery_observation = None;
        entry.inspection_sha256 = None;
        entry.identity_evidence = None;
        entry.identity = None;
        self.persist()
    }

    /// Ends an entry only after the target and transport identity have been
    /// independently proved.
    pub fn ready(&mut self, handle: EntryHandle, proof: ProvedIdentity) -> Result<()> {
        self.require_usable()?;
        let handoff_ledger_receipt = match &proof.evidence {
            IdentityEvidence::Native(evidence) => {
                Some(evidence.entry_handoff_ledger_receipt_sha256.clone())
            }
            _ => None,
        };
        let current_ledger_receipt = self.stored.receipt_sha256.clone();
        if evidence_route(&proof.evidence) != handle.route {
            return Err(Error::new(
                Code::DeviceChanged,
                "the proved identity belongs to another recovery route",
            ));
        }
        let identity = identity_binding(&self.binding, &proof.evidence)?;
        if identity != proof.identity {
            return Err(Error::new(
                Code::DeviceChanged,
                "the proved recovery identity changed",
            ));
        }
        let entry = self.entry_mut(handle)?;
        require_all_observed(entry)?;
        require_complete_inventory(entry)?;
        if entry.state == EntryState::InspectionRequired {
            return Err(refused("the recovery entry requires inspection"));
        }
        if handle.route == EntryRoute::Native
            && (!matches!(entry.state, EntryState::HandoffRequired | EntryState::Ready)
                || entry.recovery_observation.is_none())
        {
            return Err(refused(
                "the native dispatcher cannot complete before recovery observation",
            ));
        }
        match &entry.identity {
            Some(existing)
                if existing == &identity
                    && entry.identity_evidence.as_ref() == Some(&proof.evidence)
                    && entry.state == EntryState::Ready =>
            {
                return Ok(())
            }
            Some(_) => {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the proved recovery identity changed",
                ))
            }
            None => {}
        }
        if entry.route == EntryRoute::Native
            && (entry.state != EntryState::HandoffRequired || entry.handoff_sha256.is_none())
        {
            return Err(refused("the native recovery handoff has not been observed"));
        }
        if entry.route == EntryRoute::Native
            && handoff_ledger_receipt.as_deref() != Some(current_ledger_receipt.as_str())
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the native session names another entry handoff ledger receipt",
            ));
        }
        entry.state = EntryState::Ready;
        if handle.route != EntryRoute::Native {
            entry.handoff_sha256 = None;
            entry.recovery_observation = None;
        }
        entry.inspection_sha256 = None;
        entry.identity_evidence = Some(proof.evidence);
        entry.identity = Some(identity);
        self.persist()
    }

    /// Converts every unresolved call in this entry into durable inspection
    /// evidence. The caller then returns `Entry::InspectionRequired`.
    pub fn inspection_required(
        &mut self,
        handle: EntryHandle,
        evidence_sha256: &str,
    ) -> Result<()> {
        self.require_usable()?;
        require_sha(evidence_sha256, "entry inspection evidence")?;
        let entry = self.entry_mut(handle)?;
        for call in &mut entry.calls {
            if call.state == CallState::Dispatching {
                call.state = CallState::InspectionRequired;
            }
        }
        entry.state = EntryState::InspectionRequired;
        entry.inspection_sha256 = Some(evidence_sha256.into());
        entry.recovery_observation = None;
        entry.identity_evidence = None;
        entry.identity = None;
        self.persist()
    }

    fn entry(&self, handle: EntryHandle) -> Result<&EntryRecord> {
        self.stored
            .entries
            .iter()
            .find(|entry| entry.operation == handle.operation && entry.route == handle.route)
            .ok_or_else(|| refused("the recovery entry has not been prepared"))
    }

    fn entry_mut(&mut self, handle: EntryHandle) -> Result<&mut EntryRecord> {
        self.stored
            .entries
            .iter_mut()
            .find(|entry| entry.operation == handle.operation && entry.route == handle.route)
            .ok_or_else(|| refused("the recovery entry has not been prepared"))
    }

    fn require_usable(&self) -> Result<()> {
        if self.poisoned {
            return Err(refused(
                "the route-entry ledger failed to persist and cannot continue",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fail_next_persist_at(&mut self, stage: PersistStage) {
        self.persist_failure = Some(stage);
    }

    fn persist(&mut self) -> Result<()> {
        self.require_usable()?;
        #[cfg(test)]
        let fail_at = self.persist_failure.take();
        validate_stored(&self.stored, &self.binding)?;
        let bytes = encode(&self.stored)?;
        let encoded = decode(&bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::new(
                Code::TooLarge,
                "the route-entry ledger exceeds its size limit",
            ));
        }
        let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let temporary = self.directory.join(format!(
            ".entry-ledger.{}.{}.tmp",
            std::process::id(),
            sequence
        ));
        let target = self.directory.join(LEDGER);
        let result = (|| {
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
            let durable = decode(&read_bounded(&target)?)?;
            #[cfg(test)]
            inject_persist_failure(fail_at, PersistStage::Readback)?;
            if durable != encoded {
                return Err(format_error("the durable route-entry ledger changed"));
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
            self.poisoned = true;
        } else {
            self.stored = encoded;
        }
        result
    }
}

#[cfg(test)]
fn inject_persist_failure(fail_at: Option<PersistStage>, stage: PersistStage) -> Result<()> {
    if fail_at == Some(stage) {
        return Err(Error::new(
            Code::Io,
            format!("injected route-entry persistence failure after {stage:?}"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosSessionEvidence {
    pub udid: String,
    pub ecid: String,
    pub hardware_model: String,
    pub product: String,
    pub ios_build: String,
    pub identity_source: String,
    pub usb_location: String,
    pub identity_receipt_sha256: String,
    pub provider_worker_sha256: String,
    pub alias: String,
    pub ssh_config_sha256: String,
    pub known_hosts_sha256: String,
    pub host_key_blob_sha256: String,
}

/// Exact USB identity observed after the owner reconnects the direct-iBEC
/// handoff. The native dispatcher receives the already bound recovery
/// transport and owns the remaining boot commands in a separate ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRecoveryObservation {
    pub mode: String,
    pub product: String,
    pub ecid: String,
    pub location: String,
    pub chip_id: String,
    pub board_id: String,
    pub serial_number: String,
    pub transition_submitted_at_unix: i64,
    #[serde(default)]
    pub observation_started_at_unix: i64,
    pub recovery_observed_at_unix: i64,
    pub observation_timeout_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSessionEvidence {
    pub run_id: String,
    pub endpoint_udid: String,
    pub boot_payload_sha256: String,
    pub dispatcher_receipt_sha256: String,
    #[serde(default)]
    pub entry_handoff_ledger_receipt_sha256: String,
    pub host_key_blob_sha256: String,
    pub ssh_config_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinuxSessionEvidence {
    pub boot_id: String,
    pub receiver_protocol: u64,
    pub receiver_board: String,
    pub receiver_ecid: String,
    pub usb_location: String,
    pub interface: String,
    pub ssh_alias: String,
    pub retained_boot_payload_sha256: String,
    pub boot_payload_sha256: String,
    pub host_key_blob_sha256: String,
    pub ssh_config_sha256: String,
    pub known_hosts_sha256: String,
}

/// Sealed provenance for the one direct iOS kloader-to-iBEC handoff.
/// Only [`Store::native_handoff`] can construct this value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffReceipt {
    launch_contract_sha256: String,
    boot_payload_sha256: String,
    entry_ledger_binding_sha256: String,
    entry_ledger_receipt_sha256: String,
    transition_request_sha256: String,
    transition_evidence_sha256: String,
    handoff_sha256: String,
    kloader: MemberReceipt,
    payload: MemberReceipt,
    payload_role: &'static str,
    transition_calls: u32,
    recovery: NativeRecoveryObservation,
}

impl HandoffReceipt {
    pub fn launch_contract_sha256(&self) -> &str {
        &self.launch_contract_sha256
    }

    pub fn boot_payload_sha256(&self) -> &str {
        &self.boot_payload_sha256
    }

    pub fn entry_ledger_binding_sha256(&self) -> &str {
        &self.entry_ledger_binding_sha256
    }

    pub fn entry_ledger_receipt_sha256(&self) -> &str {
        &self.entry_ledger_receipt_sha256
    }

    pub fn transition_request_sha256(&self) -> &str {
        &self.transition_request_sha256
    }

    pub fn transition_evidence_sha256(&self) -> &str {
        &self.transition_evidence_sha256
    }

    pub fn handoff_sha256(&self) -> &str {
        &self.handoff_sha256
    }

    pub fn kloader(&self) -> &MemberReceipt {
        &self.kloader
    }

    pub fn payload(&self) -> &MemberReceipt {
        &self.payload
    }

    pub fn payload_role(&self) -> &str {
        self.payload_role
    }

    pub fn transition_calls(&self) -> u32 {
        self.transition_calls
    }

    pub fn recovery(&self) -> &NativeRecoveryObservation {
        &self.recovery
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments, dead_code)]
    pub(crate) fn test_receipt(
        launch_contract_sha256: String,
        boot_payload_sha256: String,
        entry_ledger_binding_sha256: String,
        entry_ledger_receipt_sha256: String,
        transition_request_sha256: String,
        transition_evidence_sha256: String,
        handoff_sha256: String,
        kloader: MemberReceipt,
        payload: MemberReceipt,
        payload_role: &'static str,
        transition_calls: u32,
        recovery: NativeRecoveryObservation,
    ) -> HandoffReceipt {
        HandoffReceipt {
            launch_contract_sha256,
            boot_payload_sha256,
            entry_ledger_binding_sha256,
            entry_ledger_receipt_sha256,
            transition_request_sha256,
            transition_evidence_sha256,
            handoff_sha256,
            kloader,
            payload,
            payload_role,
            transition_calls,
            recovery,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeKloaderRequest {
    pub(crate) remote_stage: String,
    pub(crate) remote_kloader: String,
    pub(crate) remote_payload: String,
    pub(crate) marker: &'static str,
    pub(crate) kloader: MemberReceipt,
    pub(crate) payload: MemberReceipt,
    pub(crate) sha256: String,
}

pub(crate) fn native_kloader_request(binding: &RunBinding) -> Result<NativeKloaderRequest> {
    validate_target(&binding.target)?;
    if !canonical_uuid(&binding.run_id) {
        return Err(format_error("the resize run ID is invalid"));
    }
    let suffix: String = binding
        .run_id
        .chars()
        .filter(|character| *character != '-')
        .take(12)
        .collect();
    let remote_stage = format!("/private/var/tmp/orchard-p105-native-prove-{suffix}");
    let remote_kloader = format!("{remote_stage}/kloader");
    let remote_payload = format!("{remote_stage}/ibec.raw");
    let kloader = binding.routes.native.inputs.ios_kloader.clone();
    let payload = binding.routes.native.inputs.ibec_raw.clone();
    require_sha(
        &binding.routes.native.launch_contract_sha256,
        "native launch contract",
    )?;
    validate_entry_member(&kloader, "inputs/kloader", 0o755, "native iOS kloader")?;
    validate_entry_member(&payload, "inputs/iBEC.raw", 0o644, "native raw iBEC")?;
    if kloader.bytes != 52_064
        || kloader.sha256 != "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132"
        || payload.bytes != 282_624
        || payload.sha256 != "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the direct native kloader inputs are not the qualified P105 receipts",
        ));
    }
    let sha256 = digest_value(&json!({
        "action": EntryAction::KloaderIbec,
        "boot_payload_sha256": binding.routes.native.boot_payload_sha256,
        "kind": "orchard.external-resize-ios-kloader-request.v1",
        "kloader": kloader,
        "launch_contract_sha256": binding.routes.native.launch_contract_sha256,
        "marker": NATIVE_EXEC_MARKER,
        "operation": Operation::NativeProve,
        "payload": payload,
        "payload_role": NATIVE_PAYLOAD_ROLE,
        "remote": {
            "kloader": { "mode": 0o700, "path": remote_kloader },
            "payload": { "mode": 0o600, "path": remote_payload },
            "stage": remote_stage,
        },
        "schema": 1,
        "target": binding.target,
    }))?;
    Ok(NativeKloaderRequest {
        remote_stage,
        remote_kloader,
        remote_payload,
        marker: NATIVE_EXEC_MARKER,
        kloader,
        payload,
        sha256,
    })
}

pub(crate) fn native_handoff_sha256(
    request: &NativeKloaderRequest,
    transition_evidence_sha256: &str,
) -> Result<String> {
    require_sha(
        transition_evidence_sha256,
        "native kloader transition evidence",
    )?;
    digest_value(&json!({
        "action": EntryAction::KloaderIbec,
        "kind": "orchard.external-resize-ios-kloader-handoff.v1",
        "operation": Operation::NativeProve,
        "payload_role": NATIVE_PAYLOAD_ROLE,
        "remote_stage": request.remote_stage,
        "request_sha256": request.sha256,
        "schema": 1,
        "transition_evidence_sha256": transition_evidence_sha256,
    }))
}

fn recovery_inspection_sha256(
    observation: &NativeRecoveryObservation,
    reason: &str,
) -> Result<String> {
    digest_value(&json!({
        "kind": "orchard.external-resize-native-recovery-inspection.v1",
        "observation": observation,
        "reason": reason,
        "schema": 1,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    tag = "route",
    content = "evidence",
    rename_all = "kebab-case"
)]
pub enum IdentityEvidence {
    Ios(IosSessionEvidence),
    Native(NativeSessionEvidence),
    Linux(LinuxSessionEvidence),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvedIdentity {
    evidence: IdentityEvidence,
    identity: IdentityBinding,
}

impl ProvedIdentity {
    pub fn binding(&self) -> &IdentityBinding {
        &self.identity
    }

    pub(crate) fn validate_for(
        &self,
        binding: &RunBinding,
        expected_route: EntryRoute,
    ) -> Result<IdentityBinding> {
        if evidence_route(&self.evidence) != expected_route {
            return Err(Error::new(
                Code::DeviceChanged,
                "the proved identity belongs to another recovery route",
            ));
        }
        let identity = identity_binding(binding, &self.evidence)?;
        if identity != self.identity {
            return Err(Error::new(
                Code::DeviceChanged,
                "the proved recovery identity changed",
            ));
        }
        Ok(identity)
    }

    pub(crate) fn linux_boot_id(&self) -> Option<&str> {
        match &self.evidence {
            IdentityEvidence::Linux(evidence) => Some(&evidence.boot_id),
            _ => None,
        }
    }
}

pub fn ios_identity(binding: &RunBinding, evidence: &IosSessionEvidence) -> Result<ProvedIdentity> {
    let identity = ios_identity_binding(&binding.target, evidence)?;
    Ok(ProvedIdentity {
        evidence: IdentityEvidence::Ios(evidence.clone()),
        identity,
    })
}

fn ios_identity_binding(
    target: &TargetBinding,
    evidence: &IosSessionEvidence,
) -> Result<IdentityBinding> {
    validate_target(target)?;
    if !lower_hex(&evidence.udid, 40) {
        return Err(format_error("the iOS session UDID is invalid"));
    }
    if evidence.ecid != target.ecid
        || evidence.hardware_model != target.hardware_model
        || evidence.product != target.product
        || evidence.ios_build != target.ios_build
        || evidence.identity_source != "IODeviceTree:/chosen"
        || evidence.usb_location.is_empty()
        || evidence.usb_location.len() > 128
        || !evidence
            .usb_location
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the live iOS identity differs from the retained resize target",
        ));
    }
    require_sha(
        &evidence.identity_receipt_sha256,
        "live iOS identity receipt",
    )?;
    require_sha(
        &evidence.provider_worker_sha256,
        "provider identity-bound worker",
    )?;
    require_word(&evidence.alias, "iOS SSH alias")?;
    require_sha(&evidence.ssh_config_sha256, "iOS SSH config")?;
    require_sha(&evidence.known_hosts_sha256, "iOS SSH known hosts")?;
    require_sha(&evidence.host_key_blob_sha256, "iOS SSH host key")?;
    let session = json!({
        "alias": evidence.alias,
        "ecid": evidence.ecid,
        "hardware_model": evidence.hardware_model,
        "host_key_blob_sha256": evidence.host_key_blob_sha256,
        "identity_receipt_sha256": evidence.identity_receipt_sha256,
        "identity_source": evidence.identity_source,
        "ios_build": evidence.ios_build,
        "kind": "orchard.external-resize-ios-session.v2",
        "known_hosts_sha256": evidence.known_hosts_sha256,
        "product": evidence.product,
        "provider_worker_sha256": evidence.provider_worker_sha256,
        "usb_location": evidence.usb_location,
        "schema": 2,
        "ssh_config_sha256": evidence.ssh_config_sha256,
        "target": target,
        "udid": evidence.udid,
    });
    Ok(IdentityBinding {
        boot_sha256: None,
        session_sha256: digest_value(&session)?,
    })
}

pub fn native_identity(
    binding: &RunBinding,
    evidence: &NativeSessionEvidence,
) -> Result<ProvedIdentity> {
    let identity = native_identity_binding(binding, evidence)?;
    Ok(ProvedIdentity {
        evidence: IdentityEvidence::Native(evidence.clone()),
        identity,
    })
}

fn native_identity_binding(
    binding: &RunBinding,
    evidence: &NativeSessionEvidence,
) -> Result<IdentityBinding> {
    validate_target(&binding.target)?;
    if !canonical_uuid(&evidence.run_id) {
        return Err(format_error("the native recovery run ID is invalid"));
    }
    if evidence.run_id != binding.run_id {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native recovery belongs to another resize run",
        ));
    }
    if !lower_hex(&evidence.endpoint_udid, 40) {
        return Err(format_error("the native recovery endpoint is invalid"));
    }
    require_sha(&evidence.boot_payload_sha256, "native boot payload")?;
    if evidence.boot_payload_sha256 != binding.routes.native.boot_payload_sha256 {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native recovery boot payload differs from the retained route",
        ));
    }
    require_sha(&evidence.host_key_blob_sha256, "native SSH host key")?;
    require_sha(
        &evidence.dispatcher_receipt_sha256,
        "native dispatcher receipt",
    )?;
    require_sha(
        &evidence.entry_handoff_ledger_receipt_sha256,
        "native entry handoff ledger receipt",
    )?;
    require_sha(&evidence.ssh_config_sha256, "native SSH config")?;
    let boot = json!({
        "boot_payload_sha256": evidence.boot_payload_sha256,
        "kind": "orchard.external-resize-native-boot.v1",
        "run_id": evidence.run_id,
        "schema": 1,
        "target": binding.target,
    });
    let boot_sha256 = digest_value(&boot)?;
    let session = json!({
        "boot_sha256": boot_sha256,
        "dispatcher_receipt_sha256": evidence.dispatcher_receipt_sha256,
        "endpoint_udid": evidence.endpoint_udid,
        "entry_handoff_ledger_receipt_sha256": evidence.entry_handoff_ledger_receipt_sha256,
        "host_key_blob_sha256": evidence.host_key_blob_sha256,
        "kind": "orchard.external-resize-native-session.v2",
        "schema": 2,
        "ssh_config_sha256": evidence.ssh_config_sha256,
    });
    Ok(IdentityBinding {
        boot_sha256: Some(boot_sha256),
        session_sha256: digest_value(&session)?,
    })
}

pub fn linux_identity(
    binding: &RunBinding,
    evidence: &LinuxSessionEvidence,
) -> Result<ProvedIdentity> {
    let identity = linux_identity_binding(binding, evidence)?;
    Ok(ProvedIdentity {
        evidence: IdentityEvidence::Linux(evidence.clone()),
        identity,
    })
}

fn linux_identity_binding(
    binding: &RunBinding,
    evidence: &LinuxSessionEvidence,
) -> Result<IdentityBinding> {
    validate_target(&binding.target)?;
    if !canonical_v4_uuid(&evidence.boot_id) {
        return Err(format_error("the Linux recovery boot ID is invalid"));
    }
    let receiver_ecid = binding
        .target
        .ecid
        .strip_prefix("0x")
        .expect("validated target ECID");
    if evidence.receiver_protocol != 1
        || evidence.receiver_board != binding.target.hardware_model
        || evidence.receiver_ecid != receiver_ecid
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the Linux recovery receiver names another target",
        ));
    }
    if !orchard_usb::network_interface_name(&evidence.interface) {
        return Err(format_error("the Linux recovery interface name is invalid"));
    }
    require_word(&evidence.usb_location, "Linux recovery USB location")?;
    require_word(&evidence.ssh_alias, "Linux SSH alias")?;
    require_sha(
        &evidence.retained_boot_payload_sha256,
        "retained Linux boot payload",
    )?;
    require_sha(&evidence.boot_payload_sha256, "packed Linux boot payload")?;
    if evidence.retained_boot_payload_sha256 != binding.routes.linux.boot_payload_sha256 {
        return Err(Error::new(
            Code::DeviceChanged,
            "the Linux recovery route differs from the retained boot payload",
        ));
    }
    require_sha(&evidence.host_key_blob_sha256, "Linux SSH host key")?;
    require_sha(&evidence.ssh_config_sha256, "Linux SSH config")?;
    require_sha(&evidence.known_hosts_sha256, "Linux SSH known-hosts")?;
    let boot = json!({
        "boot_id": evidence.boot_id,
        "boot_payload_sha256": evidence.boot_payload_sha256,
        "retained_boot_payload_sha256": evidence.retained_boot_payload_sha256,
        "kind": "orchard.external-resize-linux-boot.v1",
        "receiver": {
            "board": evidence.receiver_board,
            "ecid": evidence.receiver_ecid,
            "protocol": evidence.receiver_protocol,
        },
        "schema": 1,
        "target": binding.target,
    });
    let boot_sha256 = digest_value(&boot)?;
    let session = json!({
        "boot_sha256": boot_sha256,
        "host_key_blob_sha256": evidence.host_key_blob_sha256,
        "interface": evidence.interface,
        "kind": "orchard.external-resize-linux-session.v2",
        "known_hosts_sha256": evidence.known_hosts_sha256,
        "schema": 2,
        "ssh_alias": evidence.ssh_alias,
        "ssh_config_sha256": evidence.ssh_config_sha256,
        "usb_location": evidence.usb_location,
    });
    Ok(IdentityBinding {
        boot_sha256: Some(boot_sha256),
        session_sha256: digest_value(&session)?,
    })
}

fn identity_binding(binding: &RunBinding, evidence: &IdentityEvidence) -> Result<IdentityBinding> {
    match evidence {
        IdentityEvidence::Ios(evidence) => ios_identity_binding(&binding.target, evidence),
        IdentityEvidence::Native(evidence) => native_identity_binding(binding, evidence),
        IdentityEvidence::Linux(evidence) => linux_identity_binding(binding, evidence),
    }
}

fn evidence_route(evidence: &IdentityEvidence) -> EntryRoute {
    match evidence {
        IdentityEvidence::Ios(_) => EntryRoute::Ios,
        IdentityEvidence::Native(_) => EntryRoute::Native,
        IdentityEvidence::Linux(_) => EntryRoute::Linux,
    }
}

/// SHA-256 of compact, recursively key-sorted JSON.
pub fn digest_value(value: &Value) -> Result<String> {
    Ok(hex_digest(&canonical_bytes(value)?))
}

fn route_for(operation: Operation) -> EntryRoute {
    match operation {
        Operation::IosPrepare
        | Operation::IosPlan
        | Operation::IosShrink
        | Operation::IosCollectTicket
        | Operation::IosVerify => EntryRoute::Ios,
        Operation::NativeProve => EntryRoute::Native,
        Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall => {
            EntryRoute::Linux
        }
    }
}

fn binding_sha256(binding: &RunBinding) -> Result<String> {
    let value = serde_json::to_value(binding)
        .map_err(|error| format_error(format!("cannot encode the resize run binding: {error}")))?;
    digest_value(&value)
}

fn validate_stored(stored: &Stored, binding: &RunBinding) -> Result<()> {
    if stored.kind != KIND || stored.schema != SCHEMA {
        return Err(format_error("the route-entry ledger schema is unsupported"));
    }
    if stored.binding_sha256 != binding_sha256(binding)? {
        return Err(Error::new(
            Code::DeviceChanged,
            "the route-entry ledger binding changed",
        ));
    }
    let mut seen = Vec::new();
    for entry in &stored.entries {
        let expected_route = route_for(entry.operation);
        if entry.route != expected_route || seen.contains(&entry.operation) {
            return Err(format_error(
                "the route-entry operation inventory is invalid",
            ));
        }
        seen.push(entry.operation);
        let expected_boot = match entry.route {
            EntryRoute::Ios => None,
            EntryRoute::Native => Some(binding.routes.native.boot_payload_sha256.as_str()),
            EntryRoute::Linux => Some(binding.routes.linux.boot_payload_sha256.as_str()),
        };
        if entry.boot_payload_sha256.as_deref() != expected_boot {
            return Err(Error::new(
                Code::DeviceChanged,
                "the route-entry boot payload changed",
            ));
        }
        let mut actions = Vec::new();
        for (index, call) in entry.calls.iter().enumerate() {
            require_sha(&call.request_sha256, "entry call request")?;
            if call.calls != 1 || actions.contains(&call.action) {
                return Err(format_error("the route-entry call inventory is invalid"));
            }
            actions.push(call.action);
            match call.state {
                CallState::Dispatching | CallState::InspectionRequired
                    if call.evidence_sha256.is_none() => {}
                CallState::Observed if call.evidence_sha256.is_some() => {
                    require_sha(
                        call.evidence_sha256.as_deref().unwrap(),
                        "entry call evidence",
                    )?;
                }
                _ => return Err(format_error("the route-entry call evidence is invalid")),
            }
            if index > 0
                && entry.calls[..index].iter().any(|prior| {
                    prior.state != CallState::Observed || prior.evidence_sha256.is_none()
                })
            {
                return Err(format_error(
                    "the route-entry action begins before its prior call completed",
                ));
            }
        }
        if !action_inventory(entry.operation).starts_with(&actions) {
            return Err(format_error("the route-entry action order is invalid"));
        }
        match entry.state {
            EntryState::Preparing
                if entry.handoff_sha256.is_none()
                    && entry.recovery_observation.is_none()
                    && entry.inspection_sha256.is_none()
                    && entry.identity_evidence.is_none()
                    && entry.identity.is_none()
                    && entry
                        .calls
                        .iter()
                        .all(|call| call.state != CallState::InspectionRequired) => {}
            EntryState::HandoffRequired
                if entry.handoff_sha256.is_some()
                    && entry.inspection_sha256.is_none()
                    && entry.identity_evidence.is_none()
                    && entry.identity.is_none() =>
            {
                require_sha(
                    entry.handoff_sha256.as_deref().unwrap(),
                    "entry handoff evidence",
                )?;
                if let Some(observation) = &entry.recovery_observation {
                    if entry.route != EntryRoute::Native {
                        return Err(format_error(
                            "a non-native handoff carries recovery USB evidence",
                        ));
                    }
                    validate_native_recovery(binding, observation)?;
                }
                require_all_observed(entry)?;
                if entry.route == EntryRoute::Native && !has_complete_inventory(entry) {
                    return Err(format_error(
                        "the native recovery handoff lacks its entry call",
                    ));
                }
            }
            EntryState::Ready
                if entry.inspection_sha256.is_none()
                    && entry.identity_evidence.is_some()
                    && entry.identity.is_some() =>
            {
                match entry.route {
                    EntryRoute::Native
                        if entry.handoff_sha256.is_some()
                            && entry.recovery_observation.is_some() =>
                    {
                        require_sha(
                            entry.handoff_sha256.as_deref().unwrap(),
                            "native entry handoff evidence",
                        )?;
                        validate_native_recovery(
                            binding,
                            entry.recovery_observation.as_ref().unwrap(),
                        )?;
                    }
                    EntryRoute::Native => {
                        return Err(format_error(
                            "the ready native entry lacks its recovery handoff evidence",
                        ))
                    }
                    _ if entry.handoff_sha256.is_none() && entry.recovery_observation.is_none() => {
                    }
                    _ => {
                        return Err(format_error(
                            "a ready non-native entry retains handoff evidence",
                        ))
                    }
                }
                let evidence = entry.identity_evidence.as_ref().unwrap();
                if evidence_route(evidence) != entry.route
                    || identity_binding(binding, evidence)? != *entry.identity.as_ref().unwrap()
                {
                    return Err(Error::new(
                        Code::DeviceChanged,
                        "the retained recovery identity changed",
                    ));
                }
                if !has_complete_inventory(entry) {
                    return Err(format_error(
                        "the ready recovery entry lacks its call inventory",
                    ));
                }
                require_all_observed(entry)?;
                require_complete_inventory(entry)?;
            }
            EntryState::InspectionRequired
                if entry.identity_evidence.is_none()
                    && entry.identity.is_none()
                    && entry.recovery_observation.is_none()
                    && (entry.inspection_sha256.is_some()
                        || entry
                            .calls
                            .iter()
                            .any(|call| call.state == CallState::InspectionRequired)) =>
            {
                if let Some(evidence) = &entry.inspection_sha256 {
                    require_sha(evidence, "entry inspection evidence")?;
                }
            }
            _ => return Err(format_error("the route-entry state is inconsistent")),
        }
    }
    Ok(())
}

fn validate_target(target: &TargetBinding) -> Result<()> {
    if target.board != "p105"
        || target.hardware_model != "p105ap"
        || target.product != "iPad2,5"
        || target.ios_build != "13G36"
        || !canonical_ecid(&target.ecid)
        || target.capacity_bytes != 64_000_000_000
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the route-entry target is not the qualified P105",
        ));
    }
    Ok(())
}

fn validate_native_recovery(
    binding: &RunBinding,
    observation: &NativeRecoveryObservation,
) -> Result<()> {
    validate_target(&binding.target)?;
    let expected = u64::from_str_radix(
        binding
            .target
            .ecid
            .strip_prefix("0x")
            .expect("validated P105 ECID"),
        16,
    )
    .expect("validated P105 ECID");
    let location = observation.location.strip_prefix("0x");
    let observed_within_window = observation
        .recovery_observed_at_unix
        .checked_sub(observation.observation_started_at_unix)
        .is_some_and(|elapsed| elapsed <= observation.observation_timeout_seconds as i64);
    if observation.mode != "recovery"
        || observation.product != "Apple Mobile Device (Recovery Mode)"
        || observation.ecid != format!("{expected:016x}")
        || observation.chip_id != "8942"
        || observation.board_id != "0a"
        || !location.is_some_and(|value| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        || observation.serial_number.is_empty()
        || observation.serial_number.len() > 64
        || !observation
            .serial_number
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
        || observation.transition_submitted_at_unix <= 0
        || observation.observation_started_at_unix < observation.transition_submitted_at_unix
        || observation.recovery_observed_at_unix < observation.observation_started_at_unix
        || observation.observation_timeout_seconds != 30
        || !observed_within_window
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the observed native recovery identity differs from the qualified P105 target",
        ));
    }
    Ok(())
}

fn validate_entry_member(member: &MemberReceipt, path: &str, mode: u32, name: &str) -> Result<()> {
    if member.path != path || member.bytes == 0 || member.mode != mode {
        return Err(format_error(format!("the {name} receipt is invalid")));
    }
    require_sha(&member.sha256, name)
}

fn require_all_observed(entry: &EntryRecord) -> Result<()> {
    if entry
        .calls
        .iter()
        .any(|call| call.state != CallState::Observed)
    {
        return Err(refused("a device call is still unresolved"));
    }
    Ok(())
}

fn has_complete_inventory(entry: &EntryRecord) -> bool {
    let inventory = action_inventory(entry.operation);
    entry.calls.len() == inventory.len()
        && entry
            .calls
            .iter()
            .map(|call| call.action)
            .eq(inventory.iter().copied())
}

fn require_complete_inventory(entry: &EntryRecord) -> Result<()> {
    if !has_complete_inventory(entry) {
        return Err(refused("the recovery entry call inventory is incomplete"));
    }
    Ok(())
}

fn require_action(entry: &EntryRecord, action: EntryAction) -> Result<()> {
    let inventory = action_inventory(entry.operation);
    if entry.calls.iter().any(|call| call.action == action) {
        return Ok(());
    }
    if inventory.get(entry.calls.len()) != Some(&action) {
        return Err(format_error("the route-entry action order is invalid"));
    }
    if entry
        .calls
        .iter()
        .any(|call| call.state != CallState::Observed || call.evidence_sha256.is_none())
    {
        return Err(refused(
            "the prior recovery entry call has not been observed",
        ));
    }
    Ok(())
}

fn action_inventory(operation: Operation) -> &'static [EntryAction] {
    match operation {
        Operation::NativeProve => &[EntryAction::KloaderIbec],
        Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall => {
            &[EntryAction::KloaderIbss, EntryAction::StartLinuxRecovery]
        }
        Operation::IosPrepare
        | Operation::IosPlan
        | Operation::IosShrink
        | Operation::IosCollectTicket
        | Operation::IosVerify => &[],
    }
}

fn require_word(value: &str, name: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 96
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(format_error(format!("the {name} is invalid")));
    }
    Ok(())
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if !lower_hex(value, 64) {
        return Err(format_error(format!(
            "the {name} is not a lowercase SHA-256"
        )));
    }
    Ok(())
}

fn lower_hex(value: &str, bytes: usize) -> bool {
    value.len() == bytes
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.as_bytes().get(8) == Some(&b'-')
        && value.as_bytes().get(13) == Some(&b'-')
        && value.as_bytes().get(18) == Some(&b'-')
        && value.as_bytes().get(23) == Some(&b'-')
        && value.bytes().enumerate().all(|(index, byte)| {
            [8, 13, 18, 23].contains(&index)
                || byte.is_ascii_digit()
                || (b'a'..=b'f').contains(&byte)
        })
}

fn canonical_v4_uuid(value: &str) -> bool {
    canonical_uuid(value)
        && value.as_bytes().get(14) == Some(&b'4')
        && value
            .as_bytes()
            .get(19)
            .is_some_and(|byte| matches!(byte, b'8' | b'9' | b'a' | b'b'))
}

fn encode(stored: &Stored) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(stored)
        .map_err(|error| format_error(format!("cannot encode route-entry ledger: {error}")))?;
    value
        .as_object_mut()
        .expect("stored entry ledger")
        .remove("receipt_sha256");
    let receipt_sha256 = digest_value(&value)?;
    value
        .as_object_mut()
        .expect("stored entry ledger")
        .insert("receipt_sha256".into(), Value::String(receipt_sha256));
    canonical_bytes(&value)
}

fn decode(bytes: &[u8]) -> Result<Stored> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!("the route-entry ledger is invalid JSON: {error}"))
    })?;
    if canonical_bytes(&value)? != bytes {
        return Err(format_error("the route-entry ledger is not canonical JSON"));
    }
    let mut body = value
        .as_object()
        .cloned()
        .ok_or_else(|| format_error("the route-entry ledger is not one object"))?;
    let receipt = body
        .remove("receipt_sha256")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| format_error("the route-entry ledger has no receipt"))?;
    require_sha(&receipt, "route-entry ledger receipt")?;
    if receipt != digest_value(&Value::Object(body))? {
        return Err(format_error("the route-entry ledger receipt is incorrect"));
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format_error(format!("the route-entry ledger schema is invalid: {error}")))
}

fn canonical_bytes(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical(value.clone()))
        .map_err(|error| format_error(format!("cannot encode canonical JSON: {error}")))
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        Value::Object(values) => {
            let mut ordered = Map::new();
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_by(|left, right| left.0.cmp(&right.0));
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
    let mut create = OpenOptions::new();
    create.read(true).write(true).create_new(true);
    private_options(&mut create, 0o600);
    let file = match create.open(&path) {
        Ok(file) => {
            file.sync_all().context(path.display())?;
            sync_dir(directory)?;
            file
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut open = OpenOptions::new();
            open.read(true).write(true);
            private_options(&mut open, 0);
            open.open(&path).context(path.display())?
        }
        Err(error) => return Err(Error::from(error).context(path.display())),
    };
    validate_private_file(&path, &file, 0)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(Error::new(
            Code::Locked,
            "another process holds the route-entry ledger",
        )),
        Err(fs::TryLockError::Error(error)) => Err(Error::from(error).context(path.display())),
    }
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    private_options(&mut options, 0o600);
    let file = options.open(path).context(path.display())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).context(path.display())?;
    }
    Ok(file)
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !metadata.file_type().is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o7777 != 0o700
        {
            return Err(refused(
                "the resize run directory is not a private owned directory",
            ));
        }
    }
    #[cfg(not(unix))]
    if !metadata.file_type().is_dir() {
        return Err(refused("the resize run path is not a directory"));
    }
    Ok(())
}

fn validate_private_file(path: &Path, file: &File, size: u64) -> Result<()> {
    let metadata = file.metadata().context(path.display())?;
    let named = fs::symlink_metadata(path).context(path.display())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !metadata.file_type().is_file()
            || !named.file_type().is_file()
            || metadata.dev() != named.dev()
            || metadata.ino() != named.ino()
            || metadata.uid() != unsafe { libc::geteuid() }
            || named.uid() != metadata.uid()
            || metadata.mode() & 0o7777 != 0o600
            || named.mode() & 0o7777 != 0o600
            || metadata.nlink() != 1
            || named.nlink() != 1
            || metadata.len() != size
            || named.len() != size
        {
            return Err(refused(
                "a route-entry state file is not private and regular",
            ));
        }
    }
    #[cfg(not(unix))]
    if !metadata.file_type().is_file() || !named.file_type().is_file() || metadata.len() != size {
        return Err(refused("a route-entry state file is not regular"));
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    private_options(&mut options, 0);
    let mut file = options.open(path).context(path.display())?;
    let size = file.metadata().context(path.display())?.len();
    if size == 0 || size > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the route-entry ledger has an invalid size",
        ));
    }
    validate_private_file(path, &file, size)?;
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    if bytes.len() as u64 != size {
        return Err(refused("the route-entry ledger changed while it was read"));
    }
    validate_private_file(path, &file, size)?;
    Ok(bytes)
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all().context(path.display())
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> Result<()> {
    Ok(())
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
    use crate::external_resize::journal::{
        ContentReceipt, LinuxRouteBinding, MemberReceipt, NativeInputsBinding,
        NativeMaterializationBinding, NativePublicKeyBinding, NativeRouteBinding, ProviderBinding,
        ReleaseBinding, RouteBinding,
    };
    #[cfg(unix)]
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use tempfile::TempDir;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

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

    fn binding() -> RunBinding {
        RunBinding {
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: TargetBinding {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                ecid: "0x1f5e41c7da8".into(),
                capacity_bytes: 64_000_000_000,
            },
            board_data: crate::external_resize::journal::test_board_data_binding(),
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

    fn directory() -> (TempDir, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let run = temporary.path().join("run");
        #[cfg(unix)]
        {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700).create(&run).unwrap();
        }
        #[cfg(not(unix))]
        fs::create_dir(&run).unwrap();
        (temporary, run)
    }

    fn native_proof(binding: &RunBinding) -> ProvedIdentity {
        native_identity(
            binding,
            &NativeSessionEvidence {
                run_id: binding.run_id.clone(),
                endpoint_udid: "9aeaad99a945c43e3cf99559e862b83ddf2e452d".into(),
                boot_payload_sha256: A.into(),
                dispatcher_receipt_sha256: D.into(),
                entry_handoff_ledger_receipt_sha256: A.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
            },
        )
        .unwrap()
    }

    fn linux_proof(binding: &RunBinding) -> ProvedIdentity {
        linux_identity(
            binding,
            &LinuxSessionEvidence {
                boot_id: "12345678-1234-4234-8234-123456789abc".into(),
                receiver_protocol: 1,
                receiver_board: "p105ap".into(),
                receiver_ecid: "1f5e41c7da8".into(),
                usb_location: "0x2110000".into(),
                interface: "en7".into(),
                ssh_alias: "orchard-resize-linux-1f5e41c7da8-12345678123442348234123456789abc"
                    .into(),
                retained_boot_payload_sha256: D.into(),
                boot_payload_sha256: A.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
                known_hosts_sha256: A.into(),
            },
        )
        .unwrap()
    }

    #[test]
    fn an_interrupted_device_call_requires_inspection_on_reopen() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbec, B)
                .unwrap(),
            CallDisposition::Dispatch
        );
        drop(store);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        let record = reopened.record(handle).unwrap();
        assert_eq!(record.state, EntryState::InspectionRequired);
        assert_eq!(record.calls[0].state, CallState::InspectionRequired);
        assert_eq!(
            reopened
                .begin_call(handle, EntryAction::KloaderIbec, B)
                .unwrap(),
            CallDisposition::InspectionRequired
        );
    }

    #[test]
    fn linux_kdfu_receipts_can_recover_only_automatic_interruption_state() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbss, A)
            .unwrap();
        drop(store);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        reopened.resume_interrupted_linux_kdfu(handle, A).unwrap();
        assert_eq!(
            reopened.record(handle).unwrap().calls[0].state,
            CallState::Dispatching
        );
        drop(reopened);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        reopened
            .observe_interrupted_linux_kdfu(handle, A, B)
            .unwrap();
        assert_eq!(
            reopened.record(handle).unwrap().calls[0].state,
            CallState::Observed
        );

        let explicit = reopened.start(Operation::LinuxApply).unwrap();
        reopened
            .begin_call(explicit, EntryAction::KloaderIbss, C)
            .unwrap();
        reopened.inspection_required(explicit, D).unwrap();
        assert_eq!(
            reopened
                .resume_interrupted_linux_kdfu(explicit, C)
                .unwrap_err()
                .code,
            Code::Refused
        );
    }

    #[test]
    fn an_ambiguous_observation_can_require_inspection_before_a_call() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        store.inspection_required(handle, D).unwrap();
        drop(store);
        let reopened = Store::open_or_create(&run, &binding).unwrap();
        let record = reopened.record(handle).unwrap();
        assert_eq!(record.state, EntryState::InspectionRequired);
        assert_eq!(record.inspection_sha256.as_deref(), Some(D));
    }

    #[test]
    fn an_observed_call_is_reused_without_a_second_dispatch() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbec, A)
                .unwrap(),
            CallDisposition::Dispatch
        );
        store
            .observe_call(handle, EntryAction::KloaderIbec, C)
            .unwrap();
        drop(store);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        assert_eq!(
            reopened
                .begin_call(handle, EntryAction::KloaderIbec, A)
                .unwrap(),
            CallDisposition::AlreadyObserved {
                evidence_sha256: C.into()
            }
        );
        let error = reopened
            .begin_call(handle, EntryAction::KloaderIbec, B)
            .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
    }

    #[test]
    fn native_handoff_receipt_is_issued_only_from_the_bound_observed_call() {
        let (_temporary, run) = directory();
        let mut binding = binding();
        binding.routes.native.inputs.ios_kloader.bytes = 52_064;
        binding.routes.native.inputs.ios_kloader.sha256 =
            "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132".into();
        binding.routes.native.inputs.ibec_raw.bytes = 282_624;
        binding.routes.native.inputs.ibec_raw.sha256 =
            "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9".into();
        binding.routes.native.boot_payload_sha256 =
            super::super::journal::native_boot_payload_sha256(&binding).unwrap();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        assert_eq!(
            store.native_handoff(handle).unwrap_err().code,
            Code::Refused
        );
        let request = native_kloader_request(&binding).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
                .unwrap(),
            CallDisposition::Dispatch
        );
        store
            .observe_call(handle, EntryAction::KloaderIbec, C)
            .unwrap();
        let handoff = native_handoff_sha256(&request, C).unwrap();
        store.handoff_required(handle, &handoff).unwrap();
        assert_eq!(
            store.native_handoff(handle).unwrap_err().code,
            Code::Refused
        );
        let recovery = NativeRecoveryObservation {
            mode: "recovery".into(),
            product: "Apple Mobile Device (Recovery Mode)".into(),
            ecid: "000001f5e41c7da8".into(),
            location: "0x2110000".into(),
            chip_id: "8942".into(),
            board_id: "0a".into(),
            serial_number: "F4KJQ5SNF195".into(),
            transition_submitted_at_unix: 1_800_000_000,
            observation_started_at_unix: 1_800_003_600,
            recovery_observed_at_unix: 1_800_003_619,
            observation_timeout_seconds: 30,
        };
        store
            .observe_native_recovery(handle, recovery.clone())
            .unwrap();
        drop(store);
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        store.handoff_required(handle, &handoff).unwrap();
        assert_eq!(
            store.handoff_required(handle, D).unwrap_err().code,
            Code::DeviceChanged
        );
        assert_eq!(
            store.record(handle).unwrap().recovery_observation.as_ref(),
            Some(&recovery)
        );

        let receipt = store.native_handoff(handle).unwrap();
        assert_eq!(receipt.launch_contract_sha256(), D);
        assert_eq!(
            receipt.boot_payload_sha256(),
            binding.routes.native.boot_payload_sha256
        );
        assert_eq!(receipt.transition_request_sha256(), request.sha256);
        assert_eq!(receipt.transition_evidence_sha256(), C);
        assert_eq!(receipt.handoff_sha256(), handoff);
        assert_eq!(receipt.kloader(), &binding.routes.native.inputs.ios_kloader);
        assert_eq!(receipt.payload(), &binding.routes.native.inputs.ibec_raw);
        assert_eq!(receipt.payload_role(), "native-recovery-ibec");
        assert_eq!(receipt.transition_calls(), 1);
        assert_eq!(receipt.recovery(), &recovery);
        assert_eq!(
            receipt.entry_ledger_binding_sha256(),
            store.binding_sha256()
        );
        assert_eq!(
            receipt.entry_ledger_receipt_sha256(),
            store.receipt_sha256()
        );
        let mut session = NativeSessionEvidence {
            run_id: binding.run_id.clone(),
            endpoint_udid: "9aeaad99a945c43e3cf99559e862b83ddf2e452d".into(),
            boot_payload_sha256: binding.routes.native.boot_payload_sha256.clone(),
            dispatcher_receipt_sha256: B.into(),
            entry_handoff_ledger_receipt_sha256: A.into(),
            host_key_blob_sha256: C.into(),
            ssh_config_sha256: D.into(),
        };
        let changed_identity = native_identity(&binding, &session).unwrap();
        assert_eq!(
            store.ready(handle, changed_identity).unwrap_err().code,
            Code::DeviceChanged
        );
        assert_eq!(
            store.record(handle).unwrap().state,
            EntryState::HandoffRequired
        );
        session.entry_handoff_ledger_receipt_sha256 = receipt.entry_ledger_receipt_sha256().into();
        let identity = native_identity(&binding, &session).unwrap();
        let handoff_ledger_receipt = store.receipt_sha256().to_owned();
        store.ready(handle, identity).unwrap();
        assert_ne!(store.receipt_sha256(), handoff_ledger_receipt);
        let ready = store.record(handle).unwrap();
        assert_eq!(ready.state, EntryState::Ready);
        assert_eq!(ready.recovery_observation.as_ref(), Some(&recovery));
        assert_eq!(store.native_handoff(handle).unwrap(), receipt);
        drop(store);
        let store = Store::open_or_create(&run, &binding).unwrap();
        assert_eq!(store.native_handoff(handle).unwrap(), receipt);
    }

    #[test]
    fn recovery_observation_window_starts_after_the_manual_reconnect() {
        let binding = binding();
        let observation = NativeRecoveryObservation {
            mode: "recovery".into(),
            product: "Apple Mobile Device (Recovery Mode)".into(),
            ecid: "000001f5e41c7da8".into(),
            location: "0x2110000".into(),
            chip_id: "8942".into(),
            board_id: "0a".into(),
            serial_number: "F4KJQ5SNF195".into(),
            transition_submitted_at_unix: 1_800_000_000,
            observation_started_at_unix: 1_800_000_120,
            recovery_observed_at_unix: 1_800_000_149,
            observation_timeout_seconds: 30,
        };
        validate_native_recovery(&binding, &observation).unwrap();

        let mut start_before_submission = observation.clone();
        start_before_submission.observation_started_at_unix = 1_799_999_999;
        assert_eq!(
            validate_native_recovery(&binding, &start_before_submission)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );

        let mut observed_before_start = observation.clone();
        observed_before_start.recovery_observed_at_unix = 1_800_000_119;
        assert_eq!(
            validate_native_recovery(&binding, &observed_before_start)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );

        let mut observed_late = observation.clone();
        observed_late.recovery_observed_at_unix = 1_800_000_151;
        assert_eq!(
            validate_native_recovery(&binding, &observed_late)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );

        assert_ne!(
            recovery_inspection_sha256(&observation, "test").unwrap(),
            recovery_inspection_sha256(&observed_late, "test").unwrap()
        );
    }

    #[test]
    fn native_handoff_rejects_unqualified_or_role_swapped_inputs() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        assert_eq!(
            store.native_handoff(handle).unwrap_err().code,
            Code::DeviceChanged
        );
        let ios = store.start(Operation::IosPlan).unwrap();
        assert_eq!(store.native_handoff(ios).unwrap_err().code, Code::Refused);
    }

    #[test]
    fn changed_recovery_observation_is_durably_inspection_required() {
        let (_temporary, run) = directory();
        let mut binding = binding();
        binding.routes.native.inputs.ios_kloader.bytes = 52_064;
        binding.routes.native.inputs.ios_kloader.sha256 =
            "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132".into();
        binding.routes.native.inputs.ibec_raw.bytes = 282_624;
        binding.routes.native.inputs.ibec_raw.sha256 =
            "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9".into();
        binding.routes.native.boot_payload_sha256 =
            super::super::journal::native_boot_payload_sha256(&binding).unwrap();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let request = native_kloader_request(&binding).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
            .unwrap();
        store
            .observe_call(handle, EntryAction::KloaderIbec, C)
            .unwrap();
        store
            .handoff_required(handle, &native_handoff_sha256(&request, C).unwrap())
            .unwrap();
        let recovery = NativeRecoveryObservation {
            mode: "recovery".into(),
            product: "Apple Mobile Device (Recovery Mode)".into(),
            ecid: "000001f5e41c7da8".into(),
            location: "0x2110000".into(),
            chip_id: "8942".into(),
            board_id: "0a".into(),
            serial_number: "F4KJQ5SNF195".into(),
            transition_submitted_at_unix: 1_800_000_000,
            observation_started_at_unix: 1_800_000_010,
            recovery_observed_at_unix: 1_800_000_019,
            observation_timeout_seconds: 30,
        };
        store
            .observe_native_recovery(handle, recovery.clone())
            .unwrap();
        let mut changed = recovery;
        changed.location = "0x2110001".into();
        assert_eq!(
            store
                .observe_native_recovery(handle, changed)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        drop(store);
        let reopened = Store::open_or_create(&run, &binding).unwrap();
        assert_eq!(
            reopened.record(handle).unwrap().state,
            EntryState::InspectionRequired
        );
        assert_eq!(
            reopened.native_handoff(handle).unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn handoff_and_ready_states_keep_canonical_identities() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let ios = store.start(Operation::IosPrepare).unwrap();
        store.handoff_required(ios, A).unwrap();
        assert_eq!(
            store.record(ios).unwrap().state,
            EntryState::HandoffRequired
        );
        let identity = ios_identity(
            &binding,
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
                alias: "orchard-resize-ios-1f5e41c7da8".into(),
                ssh_config_sha256: B.into(),
                known_hosts_sha256: A.into(),
                host_key_blob_sha256: C.into(),
            },
        )
        .unwrap();
        store.ready(ios, identity.clone()).unwrap();
        assert_eq!(
            store.record(ios).unwrap().identity,
            Some(identity.binding().clone())
        );

        let native = store.start(Operation::NativeProve).unwrap();
        assert_eq!(
            store.ready(native, identity).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn linux_ready_requires_both_entry_calls() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        let proof = linux_identity(
            &binding,
            &LinuxSessionEvidence {
                boot_id: "12345678-1234-4234-8234-123456789abc".into(),
                receiver_protocol: 1,
                receiver_board: "p105ap".into(),
                receiver_ecid: "1f5e41c7da8".into(),
                usb_location: "0x2110000".into(),
                interface: "en7".into(),
                ssh_alias: "orchard-resize-linux-1f5e41c7da8-12345678123442348234123456789abc"
                    .into(),
                retained_boot_payload_sha256: D.into(),
                boot_payload_sha256: A.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
                known_hosts_sha256: A.into(),
            },
        )
        .unwrap();
        assert_eq!(
            store.ready(handle, proof.clone()).unwrap_err().code,
            Code::Refused
        );
        store
            .begin_call(handle, EntryAction::KloaderIbss, A)
            .unwrap();
        store
            .observe_call(handle, EntryAction::KloaderIbss, B)
            .unwrap();
        assert_eq!(
            store.ready(handle, proof.clone()).unwrap_err().code,
            Code::Refused
        );
        store
            .begin_call(handle, EntryAction::StartLinuxRecovery, C)
            .unwrap();
        store
            .observe_call(handle, EntryAction::StartLinuxRecovery, D)
            .unwrap();
        store.ready(handle, proof).unwrap();
        assert_eq!(store.record(handle).unwrap().state, EntryState::Ready);
    }

    #[test]
    fn identity_receipts_have_stable_canonical_vectors() {
        let binding = binding();
        let ios = ios_identity(
            &binding,
            &IosSessionEvidence {
                udid: "af73dd5a34c97619915b3befa86654b54b97b1be".into(),
                ecid: binding.target.ecid.clone(),
                hardware_model: binding.target.hardware_model.clone(),
                product: binding.target.product.clone(),
                ios_build: binding.target.ios_build.clone(),
                identity_source: "IODeviceTree:/chosen".into(),
                usb_location: "0x2110000".into(),
                identity_receipt_sha256: D.into(),
                provider_worker_sha256: C.into(),
                alias: "orchard-resize-ios-1f5e41c7da8".into(),
                ssh_config_sha256: A.into(),
                known_hosts_sha256: D.into(),
                host_key_blob_sha256: B.into(),
            },
        )
        .unwrap();
        assert_eq!(ios.binding().boot_sha256, None);
        assert_eq!(
            ios.binding().session_sha256,
            "b573fd48d8364c9555e7e50383a2a2de011be6f2282c471ee3f2ea91e28c0177"
        );

        let native = native_identity(
            &binding,
            &NativeSessionEvidence {
                run_id: binding.run_id.clone(),
                endpoint_udid: "9aeaad99a945c43e3cf99559e862b83ddf2e452d".into(),
                boot_payload_sha256: A.into(),
                dispatcher_receipt_sha256: D.into(),
                entry_handoff_ledger_receipt_sha256: A.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
            },
        )
        .unwrap();
        assert_eq!(
            native.binding().boot_sha256.as_deref(),
            Some("6c964d55579ed42a8ca7ab69867b6dbf9b8ce0c105d946e2a687f792b9fb7a90")
        );
        assert_eq!(
            native.binding().session_sha256,
            "89218d18f7111b4ab8b4e8d8e8c79ec6293860e07452c0e7c257581b5c8298ff"
        );

        let linux = linux_identity(
            &binding,
            &LinuxSessionEvidence {
                boot_id: "12345678-1234-4234-8234-123456789abc".into(),
                receiver_protocol: 1,
                receiver_board: "p105ap".into(),
                receiver_ecid: "1f5e41c7da8".into(),
                usb_location: "0x2110000".into(),
                interface: "en7".into(),
                ssh_alias: "orchard-resize-linux-1f5e41c7da8-12345678123442348234123456789abc"
                    .into(),
                retained_boot_payload_sha256: D.into(),
                boot_payload_sha256: D.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
                known_hosts_sha256: A.into(),
            },
        )
        .unwrap();
        assert_eq!(
            linux.binding().boot_sha256.as_deref(),
            Some("3e018b54e8c6281b420e3b1ad7343cae81944607f4d45fe7313f12286198674e")
        );
        assert_eq!(
            linux.binding().session_sha256,
            "59dd9825ba716dba025279c0d5112b1ea1e648d12b50ca0fb18e465fd513be12"
        );
    }

    #[test]
    fn linux_identity_rejects_a_swapped_receiver() {
        let binding = binding();
        let mut evidence = LinuxSessionEvidence {
            boot_id: "12345678-1234-4234-8234-123456789abc".into(),
            receiver_protocol: 1,
            receiver_board: "p105ap".into(),
            receiver_ecid: "1f5e41c7da8".into(),
            usb_location: "0x2110000".into(),
            interface: "en7".into(),
            ssh_alias: "orchard-resize-linux-1f5e41c7da8-12345678123442348234123456789abc".into(),
            retained_boot_payload_sha256: D.into(),
            boot_payload_sha256: D.into(),
            host_key_blob_sha256: B.into(),
            ssh_config_sha256: C.into(),
            known_hosts_sha256: A.into(),
        };
        evidence.receiver_board = "n51ap".into();
        assert_eq!(
            linux_identity(&binding, &evidence).unwrap_err().code,
            Code::DeviceChanged
        );
        evidence.receiver_board = "p105ap".into();
        evidence.interface = "en7 -oX".into();
        assert_eq!(
            linux_identity(&binding, &evidence).unwrap_err().code,
            Code::Format
        );
        evidence.interface = "en7".into();
        evidence.known_hosts_sha256.clear();
        assert_eq!(
            linux_identity(&binding, &evidence).unwrap_err().code,
            Code::Format
        );
    }

    #[test]
    fn identities_require_the_retained_run_and_route_receipts() {
        let binding = binding();
        let mut native = NativeSessionEvidence {
            run_id: binding.run_id.clone(),
            endpoint_udid: "9aeaad99a945c43e3cf99559e862b83ddf2e452d".into(),
            boot_payload_sha256: A.into(),
            dispatcher_receipt_sha256: D.into(),
            entry_handoff_ledger_receipt_sha256: A.into(),
            host_key_blob_sha256: B.into(),
            ssh_config_sha256: C.into(),
        };
        native.run_id = "22345678-1234-4234-8234-123456789abc".into();
        assert_eq!(
            native_identity(&binding, &native).unwrap_err().code,
            Code::DeviceChanged
        );
        native.run_id = binding.run_id.clone();
        native.boot_payload_sha256 = B.into();
        assert_eq!(
            native_identity(&binding, &native).unwrap_err().code,
            Code::DeviceChanged
        );

        let mut linux = LinuxSessionEvidence {
            boot_id: "12345678-1234-4234-8234-123456789abc".into(),
            receiver_protocol: 1,
            receiver_board: "p105ap".into(),
            receiver_ecid: "1f5e41c7da8".into(),
            usb_location: "0x2110000".into(),
            interface: "en7".into(),
            ssh_alias: "orchard-resize-linux-1f5e41c7da8-12345678123442348234123456789abc".into(),
            retained_boot_payload_sha256: D.into(),
            boot_payload_sha256: A.into(),
            host_key_blob_sha256: B.into(),
            ssh_config_sha256: C.into(),
            known_hosts_sha256: A.into(),
        };
        let first = linux_identity(&binding, &linux).unwrap();
        linux.boot_payload_sha256 = B.into();
        let second = linux_identity(&binding, &linux).unwrap();
        assert_ne!(first.binding().boot_sha256, second.binding().boot_sha256);
        linux.retained_boot_payload_sha256 = A.into();
        assert_eq!(
            linux_identity(&binding, &linux).unwrap_err().code,
            Code::DeviceChanged
        );
        linux.retained_boot_payload_sha256 = D.into();
        linux.boot_id = "12345678-1234-1234-8234-123456789abc".into();
        assert_eq!(
            linux_identity(&binding, &linux).unwrap_err().code,
            Code::Format
        );
    }

    #[test]
    fn native_entry_owns_only_the_direct_kloader_call() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let native = store.start(Operation::NativeProve).unwrap();
        assert_eq!(
            store
                .begin_call(native, EntryAction::KloaderIbss, A)
                .unwrap_err()
                .code,
            Code::Format
        );
        assert_eq!(
            store
                .begin_call(native, EntryAction::KloaderIbec, A)
                .unwrap(),
            CallDisposition::Dispatch
        );
        store
            .observe_call(native, EntryAction::KloaderIbec, B)
            .unwrap();
        assert_eq!(
            store
                .begin_call(native, EntryAction::StartLinuxRecovery, C)
                .unwrap_err()
                .code,
            Code::Format
        );
        assert_eq!(
            store
                .begin_call(native, EntryAction::KloaderIbss, C)
                .unwrap_err()
                .code,
            Code::Format
        );
        assert_eq!(
            store
                .begin_call(native, EntryAction::KloaderIbec, A)
                .unwrap(),
            CallDisposition::AlreadyObserved {
                evidence_sha256: B.into()
            }
        );
        assert_eq!(store.record(native).unwrap().calls.len(), 1);

        let linux = store.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            store
                .begin_call(linux, EntryAction::StartLinuxRecovery, C)
                .unwrap_err()
                .code,
            Code::Format
        );
        assert_eq!(
            store
                .begin_call(linux, EntryAction::KloaderIbss, C)
                .unwrap(),
            CallDisposition::Dispatch
        );
    }

    #[test]
    fn linux_recovery_start_requires_an_observed_kdfu_call() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbss, A)
            .unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::StartLinuxRecovery, B)
                .unwrap_err()
                .code,
            Code::Refused
        );
        drop(store);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        let handle = reopened.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            reopened
                .begin_call(handle, EntryAction::StartLinuxRecovery, B)
                .unwrap_err()
                .code,
            Code::Refused
        );
        reopened.resume_interrupted_linux_kdfu(handle, A).unwrap();
        reopened
            .observe_call(handle, EntryAction::KloaderIbss, C)
            .unwrap();
        assert_eq!(
            reopened
                .begin_call(handle, EntryAction::StartLinuxRecovery, B)
                .unwrap(),
            CallDisposition::Dispatch
        );
    }

    #[test]
    fn an_inspection_call_cannot_be_rewritten_as_ready() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let native = store.start(Operation::NativeProve).unwrap();
        store
            .begin_call(native, EntryAction::KloaderIbec, A)
            .unwrap();
        drop(store);
        let identity = native_identity(
            &binding,
            &NativeSessionEvidence {
                run_id: binding.run_id.clone(),
                endpoint_udid: "9aeaad99a945c43e3cf99559e862b83ddf2e452d".into(),
                boot_payload_sha256: A.into(),
                dispatcher_receipt_sha256: D.into(),
                entry_handoff_ledger_receipt_sha256: A.into(),
                host_key_blob_sha256: B.into(),
                ssh_config_sha256: C.into(),
            },
        )
        .unwrap();
        rewrite(&run, |stored| {
            let entry = &mut stored.entries[0];
            entry.state = EntryState::Ready;
            entry.identity_evidence = Some(identity.evidence.clone());
            entry.identity = Some(identity.identity.clone());
        });
        assert_eq!(
            Store::open_or_create(&run, &binding).err().unwrap().code,
            Code::Format
        );
    }

    #[test]
    fn another_run_binding_cannot_reopen_the_ledger() {
        let (_temporary, run) = directory();
        let original = binding();
        let store = Store::open_or_create(&run, &original).unwrap();
        drop(store);
        let mut changed = original;
        changed.routes.native.boot_payload_sha256 = B.into();
        assert_eq!(
            Store::open_or_create(&run, &changed).err().unwrap().code,
            Code::DeviceChanged
        );

        let (_temporary, run) = directory();
        let binding = binding();
        drop(Store::open_or_create(&run, &binding).unwrap());
        let mut changed = binding;
        changed.routes.native.provider.revision = "7777777777777777777777777777777777777777".into();
        assert_eq!(
            Store::open_or_create(&run, &changed).err().unwrap().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn role_swaps_and_duplicate_inventory_are_rejected() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        store.start(Operation::NativeProve).unwrap();
        drop(store);
        rewrite(&run, |stored| {
            stored.entries[0].route = EntryRoute::Linux;
            stored.entries[0].boot_payload_sha256 = Some(D.into());
        });
        assert_eq!(
            Store::open_or_create(&run, &binding).err().unwrap().code,
            Code::Format
        );

        let (_temporary, run) = directory();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        store.start(Operation::NativeProve).unwrap();
        drop(store);
        rewrite(&run, |stored| {
            stored.entries.push(stored.entries[0].clone())
        });
        assert_eq!(
            Store::open_or_create(&run, &binding).err().unwrap().code,
            Code::Format
        );
    }

    #[test]
    fn every_persistence_fault_leaves_a_reopenable_ledger() {
        for stage in [
            PersistStage::TempFsync,
            PersistStage::Rename,
            PersistStage::DirectoryFsync,
            PersistStage::Readback,
        ] {
            let (_temporary, run) = directory();
            let binding = binding();
            let mut store = Store::open_or_create(&run, &binding).unwrap();
            store.fail_next_persist_at(stage);
            assert_eq!(
                store.start(Operation::NativeProve).unwrap_err().code,
                Code::Io
            );
            assert_eq!(
                store.start(Operation::NativeProve).unwrap_err().code,
                Code::Refused
            );
            drop(store);
            let reopened = Store::open_or_create(&run, &binding).unwrap();
            if let Some(record) = reopened
                .stored
                .entries
                .iter()
                .find(|entry| entry.operation == Operation::NativeProve)
            {
                assert_eq!(record.state, EntryState::Preparing);
                assert!(record.calls.is_empty());
            }
        }
    }

    #[test]
    fn noncanonical_and_unsafe_ledger_files_are_rejected() {
        let (_temporary, old_run) = directory();
        let binding = binding();
        drop(Store::open_or_create(&old_run, &binding).unwrap());
        rewrite(&old_run, |stored| {
            stored.kind = "orchard.external-resize-entry-ledger.v1".into();
            stored.schema = 1;
        });
        assert_eq!(
            Store::open_or_create(&old_run, &binding)
                .err()
                .unwrap()
                .code,
            Code::Format
        );

        let (_temporary, run) = directory();
        let store = Store::open_or_create(&run, &binding).unwrap();
        drop(store);
        let path = run.join(LEDGER);
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(b'\n');
        fs::write(&path, bytes).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            Store::open_or_create(&run, &binding).err().unwrap().code,
            Code::Format
        );

        let (_temporary, mode_run) = directory();
        drop(Store::open_or_create(&mode_run, &binding).unwrap());
        #[cfg(unix)]
        {
            let mode_path = mode_run.join(LEDGER);
            fs::set_permissions(&mode_path, fs::Permissions::from_mode(0o1600)).unwrap();
            assert_eq!(
                Store::open_or_create(&mode_run, &binding)
                    .err()
                    .unwrap()
                    .code,
                Code::Refused
            );
        }

        let (_temporary, directory_mode_run) = directory();
        drop(Store::open_or_create(&directory_mode_run, &binding).unwrap());
        #[cfg(unix)]
        {
            fs::set_permissions(&directory_mode_run, fs::Permissions::from_mode(0o1700)).unwrap();
            assert_eq!(
                Store::open_or_create(&directory_mode_run, &binding)
                    .err()
                    .unwrap()
                    .code,
                Code::Refused
            );
        }

        let (_temporary, receipt_run) = directory();
        drop(Store::open_or_create(&receipt_run, &binding).unwrap());
        let receipt_path = receipt_run.join(LEDGER);
        let mut receipt_value: Value =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        receipt_value["receipt_sha256"] = Value::String(A.into());
        fs::write(&receipt_path, canonical_bytes(&receipt_value).unwrap()).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            Store::open_or_create(&receipt_run, &binding)
                .err()
                .unwrap()
                .code,
            Code::Format
        );

        let (_temporary, old_schema_run) = directory();
        drop(Store::open_or_create(&old_schema_run, &binding).unwrap());
        rewrite(&old_schema_run, |stored| {
            stored.kind = "orchard.external-resize-entry-ledger.v1".into();
            stored.schema = 1;
        });
        assert_eq!(
            Store::open_or_create(&old_schema_run, &binding)
                .err()
                .unwrap()
                .code,
            Code::Format
        );

        #[cfg(unix)]
        {
            fs::remove_file(&path).unwrap();
            let target = run.join("other.json");
            fs::write(&target, b"{}").unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            symlink(&target, &path).unwrap();
            assert_eq!(
                Store::open_or_create(&run, &binding).err().unwrap().code,
                Code::Io
            );
        }
    }

    fn rewrite(run: &Path, change: impl FnOnce(&mut Stored)) {
        let path = run.join(LEDGER);
        let mut stored = decode(&fs::read(&path).unwrap()).unwrap();
        change(&mut stored);
        fs::write(&path, encode(&stored).unwrap()).unwrap();
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}
