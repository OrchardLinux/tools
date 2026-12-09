//! Durable call ledger for the transaction-bound P105 native dispatcher.
//!
//! Each record is one canonical completed prefix followed by at most one
//! uncertain intent. A completion is accepted only from the live `Store`
//! which durably created that intent. Reopening an intent therefore preserves
//! it for inspection without granting authority to manufacture a terminal.

use super::journal::{self, RunBinding, TargetBinding};
use super::native_dispatch::{
    CallIntent, CallOutcome, CallReceipt, CallState, Ledger, NativeCall, CALLS,
};
use super::run_discovery::RunLease;
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const KIND: &str = "orchard.p105-native-dispatch-ledger.v1";
const ANCHOR_KIND: &str = "orchard.p105-native-dispatch-ledger-anchor.v1";
const SCHEMA: u32 = 1;
const LEDGER: &str = "native-dispatch-ledger.json";
const ANCHOR: &str = "native-dispatch-ledger-anchor.json";
const LOCK: &str = "native-dispatch-ledger.lock";
const MAX_BYTES: u64 = 256 << 10;
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    run_id: String,
    target: TargetBinding,
    run_binding_sha256: String,
    launch_contract_sha256: String,
    boot_payload_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredCall {
    Intent { intent: CallIntent },
    Complete { receipt: CallReceipt },
}

impl StoredCall {
    fn call(&self) -> NativeCall {
        match self {
            Self::Intent { intent } => intent.call,
            Self::Complete { receipt } => receipt.intent.call,
        }
    }

    fn intent(&self) -> &CallIntent {
        match self {
            Self::Intent { intent } => intent,
            Self::Complete { receipt } => &receipt.intent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    kind: String,
    schema: u32,
    run_id: String,
    target: TargetBinding,
    run_binding_sha256: String,
    launch_contract_sha256: String,
    boot_payload_sha256: String,
    calls: Vec<StoredCall>,
    previous_receipt_sha256: Option<String>,
    receipt_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Anchor {
    kind: String,
    schema: u32,
    run_id: String,
    run_binding_sha256: String,
    ledger_receipt_sha256: String,
    previous_ledger_receipt_sha256: Option<String>,
    receipt_sha256: String,
}

/// Holds the native dispatcher ledger lock for one resize transaction.
pub struct Store {
    directory: PathBuf,
    directory_handle: File,
    _lock: File,
    binding: Binding,
    stored: Stored,
    live_intent: Option<CallIntent>,
    poisoned: Cell<bool>,
    #[cfg(test)]
    persist_failure: Option<PersistStage>,
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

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

impl Store {
    /// Opens or creates the fixed ledger inside the selected run. The live
    /// lease prevents a second location from claiming the same transaction.
    pub fn open_or_create(lease: &mut RunLease, run: &RunBinding) -> Result<Self> {
        if lease.run_id() != run.run_id || lease.target() != &run.target {
            return Err(changed(
                "the native dispatch run differs from its selected run lease",
            ));
        }
        let binding = binding(run)?;
        let directory = lease.directory().to_owned();
        let allow_create = lease.take_native_dispatch_initialization();
        let store = Self::open_bound(&directory, binding, allow_create)?;
        lease.commit_native_dispatch_initialization()?;
        Ok(store)
    }

    fn open_bound(directory: &Path, binding: Binding, allow_create: bool) -> Result<Self> {
        let directory_handle = open_directory(directory)?;
        validate_directory_identity(directory, &directory_handle)?;
        let lock = open_lock(&directory_handle, directory)?;
        match open_at(&directory_handle, LEDGER, libc::O_RDONLY) {
            Ok(_) => {
                // Completes the durability window when a prior process stopped
                // after rename and before syncing the directory.
                sync_dir(&directory_handle, directory)?;
                let bytes = read_bounded(&directory_handle, directory, LEDGER)?;
                let stored = decode(&bytes, &binding)?;
                reconcile_anchor(
                    &directory_handle,
                    directory,
                    &binding,
                    &stored,
                    allow_create,
                )?;
                let store = Self {
                    directory: directory.to_owned(),
                    directory_handle,
                    _lock: lock,
                    binding,
                    stored,
                    live_intent: None,
                    poisoned: Cell::new(false),
                    #[cfg(test)]
                    persist_failure: None,
                };
                store.validate_namespace()?;
                Ok(store)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if !allow_create {
                    return Err(refused(
                        "the resumed resize run has no native dispatch ledger",
                    ));
                }
                match open_at(&directory_handle, ANCHOR, libc::O_RDONLY) {
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Ok(_) => {
                        return Err(changed(
                            "a native dispatch anchor exists without its ledger",
                        ))
                    }
                    Err(error) => {
                        return Err(Error::from(error).context(directory.join(ANCHOR).display()))
                    }
                }
                let stored = Stored {
                    kind: KIND.into(),
                    schema: SCHEMA,
                    run_id: binding.run_id.clone(),
                    target: binding.target.clone(),
                    run_binding_sha256: binding.run_binding_sha256.clone(),
                    launch_contract_sha256: binding.launch_contract_sha256.clone(),
                    boot_payload_sha256: binding.boot_payload_sha256.clone(),
                    calls: Vec::new(),
                    previous_receipt_sha256: None,
                    receipt_sha256: String::new(),
                };
                let mut store = Self {
                    directory: directory.to_owned(),
                    directory_handle,
                    _lock: lock,
                    binding,
                    stored,
                    live_intent: None,
                    poisoned: Cell::new(false),
                    #[cfg(test)]
                    persist_failure: None,
                };
                store.persist()?;
                Ok(store)
            }
            Err(error) => Err(Error::from(error).context(directory.join(LEDGER).display())),
        }
    }

    pub fn binding_sha256(&self) -> Result<&str> {
        self.require_durable()?;
        Ok(&self.stored.run_binding_sha256)
    }

    pub fn receipt_sha256(&self) -> Result<&str> {
        self.require_durable()?;
        Ok(&self.stored.receipt_sha256)
    }

    fn require_usable(&self) -> Result<()> {
        if self.poisoned.get() {
            return Err(Error::new(
                Code::Refused,
                "the native dispatch ledger must be reopened after a storage integrity failure",
            ));
        }
        let result = self
            .validate_namespace()
            .and_then(|()| validate_stored(&self.stored, &self.binding));
        if result.is_err() {
            self.poisoned.set(true);
        }
        result
    }

    fn require_durable(&self) -> Result<()> {
        self.require_usable()?;
        let result = (|| {
            let durable = decode(
                &read_bounded(&self.directory_handle, &self.directory, LEDGER)?,
                &self.binding,
            )?;
            self.validate_namespace()?;
            if durable != self.stored {
                return Err(changed(
                    "the durable native dispatch ledger differs from memory",
                ));
            }
            let anchor = decode_anchor(&read_bounded(
                &self.directory_handle,
                &self.directory,
                ANCHOR,
            )?)?;
            validate_anchor(&anchor, &self.binding)?;
            if anchor != anchor_for(&self.stored)? {
                return Err(changed(
                    "the native dispatch ledger anchor differs from memory",
                ));
            }
            Ok(())
        })();
        if result.is_err() {
            self.poisoned.set(true);
        }
        result
    }

    fn validate_namespace(&self) -> Result<()> {
        validate_directory_identity(&self.directory, &self.directory_handle)?;
        validate_private_file(
            &self.directory_handle,
            &self.directory,
            LOCK,
            &self._lock,
            0,
        )
    }

    fn persist(&mut self) -> Result<()> {
        self.stored.previous_receipt_sha256 = if self.stored.receipt_sha256.is_empty() {
            None
        } else {
            Some(self.stored.receipt_sha256.clone())
        };
        let bytes = encode(&mut self.stored, &self.binding)?;
        let anchor = anchor_for(&self.stored)?;
        let anchor_bytes = encode_anchor(&anchor)?;
        let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let temporary = format!(
            ".native-dispatch-ledger.{}.{}.tmp",
            std::process::id(),
            sequence
        );
        let anchor_temporary = format!(
            ".native-dispatch-ledger-anchor.{}.{}.tmp",
            std::process::id(),
            sequence
        );
        let result = (|| {
            self.validate_namespace()?;
            let temporary_path = self.directory.join(&temporary);
            let mut file = create_private(&self.directory_handle, &self.directory, &temporary)?;
            file.write_all(&bytes).context(temporary_path.display())?;
            file.sync_all().context(temporary_path.display())?;
            validate_private_file(
                &self.directory_handle,
                &self.directory,
                &temporary,
                &file,
                bytes.len() as u64,
            )?;
            self.fail(PersistStage::TempFsync)?;
            rename_at(&self.directory_handle, &temporary, LEDGER)
                .context(self.directory.join(LEDGER).display())?;
            self.fail(PersistStage::Rename)?;
            sync_dir(&self.directory_handle, &self.directory)?;
            self.fail(PersistStage::DirectoryFsync)?;
            let durable = read_bounded(&self.directory_handle, &self.directory, LEDGER)?;
            self.fail(PersistStage::Readback)?;
            if durable != bytes || decode(&durable, &self.binding)? != self.stored {
                return Err(format_error(
                    "the durable native dispatch ledger changed during publication",
                ));
            }
            let anchor_temporary_path = self.directory.join(&anchor_temporary);
            let mut anchor_file =
                create_private(&self.directory_handle, &self.directory, &anchor_temporary)?;
            anchor_file
                .write_all(&anchor_bytes)
                .context(anchor_temporary_path.display())?;
            anchor_file
                .sync_all()
                .context(anchor_temporary_path.display())?;
            validate_private_file(
                &self.directory_handle,
                &self.directory,
                &anchor_temporary,
                &anchor_file,
                anchor_bytes.len() as u64,
            )?;
            self.fail(PersistStage::AnchorTempFsync)?;
            rename_at(&self.directory_handle, &anchor_temporary, ANCHOR)
                .context(self.directory.join(ANCHOR).display())?;
            self.fail(PersistStage::AnchorRename)?;
            sync_dir(&self.directory_handle, &self.directory)?;
            self.fail(PersistStage::AnchorDirectoryFsync)?;
            let durable_anchor = read_bounded(&self.directory_handle, &self.directory, ANCHOR)?;
            self.fail(PersistStage::AnchorReadback)?;
            if durable_anchor != anchor_bytes || decode_anchor(&durable_anchor)? != anchor {
                return Err(format_error(
                    "the durable native dispatch ledger anchor changed during publication",
                ));
            }
            self.validate_namespace()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlink_at(&self.directory_handle, &temporary);
            let _ = unlink_at(&self.directory_handle, &anchor_temporary);
        }
        result
    }

    #[cfg(test)]
    fn fail(&mut self, stage: PersistStage) -> Result<()> {
        if self.persist_failure == Some(stage) {
            self.persist_failure = None;
            Err(Error::new(
                Code::Io,
                "simulated native dispatch ledger persistence failure",
            ))
        } else {
            Ok(())
        }
    }

    #[cfg(not(test))]
    fn fail(&mut self, _stage: PersistStage) -> Result<()> {
        Ok(())
    }
}

impl Ledger for Store {
    fn state(&mut self, call: NativeCall) -> Result<CallState> {
        self.require_durable()?;
        let index = call_index(call);
        Ok(match self.stored.calls.get(index) {
            Some(StoredCall::Intent { intent }) => CallState::Intent(intent.clone()),
            Some(StoredCall::Complete { receipt }) => CallState::Complete(receipt.clone()),
            None => CallState::Fresh,
        })
    }

    fn begin(&mut self, intent: &CallIntent) -> Result<()> {
        self.require_durable()?;
        validate_intent(intent, &self.binding)?;
        let Some(expected) = CALLS.get(self.stored.calls.len()) else {
            return Err(refused("the native dispatch ledger is already complete"));
        };
        if intent.call != *expected {
            return Err(format_error(
                "the native call intent is not at the dispatch frontier",
            ));
        }
        self.stored.calls.push(StoredCall::Intent {
            intent: intent.clone(),
        });
        if let Err(error) = self.persist() {
            self.poisoned.set(true);
            return Err(error);
        }
        self.live_intent = Some(intent.clone());
        Ok(())
    }

    fn finish(&mut self, receipt: &CallReceipt) -> Result<()> {
        self.require_durable()?;
        validate_receipt(receipt, &self.binding)?;
        if let Some(StoredCall::Complete { receipt: existing }) = self.stored.calls.last() {
            if existing != receipt {
                return Err(changed(
                    "the completed native call has different terminal evidence",
                ));
            }
            return Ok(());
        }
        if self.live_intent.as_ref() != Some(&receipt.intent) {
            return Err(refused(
                "the native call completion lacks live intent authority",
            ));
        }
        let Some(StoredCall::Intent { intent }) = self.stored.calls.last() else {
            return Err(refused("the native call has no durable intent"));
        };
        if intent != &receipt.intent {
            return Err(changed(
                "the native call completion differs from its durable intent",
            ));
        }
        let last = self.stored.calls.len() - 1;
        self.stored.calls[last] = StoredCall::Complete {
            receipt: receipt.clone(),
        };
        if let Err(error) = self.persist() {
            self.poisoned.set(true);
            self.live_intent = None;
            return Err(error);
        }
        self.live_intent = None;
        Ok(())
    }
}

fn binding(run: &RunBinding) -> Result<Binding> {
    journal::validate_target_binding(&run.target)?;
    if !canonical_uuid(&run.run_id)
        || run.routes.native.name != "p105-resize-native"
        || !sha256_text(&run.routes.native.launch_contract_sha256)
        || !sha256_text(&run.routes.native.boot_payload_sha256)
        || run.routes.native.boot_payload_sha256 != journal::native_boot_payload_sha256(run)?
    {
        return Err(format_error(
            "the native dispatch run binding is not qualified",
        ));
    }
    let value = serde_json::to_value(run)
        .map_err(|error| format_error(format!("cannot encode native dispatch binding: {error}")))?;
    Ok(Binding {
        run_id: run.run_id.clone(),
        target: run.target.clone(),
        run_binding_sha256: sha256(&canonical_bytes(&value)?),
        launch_contract_sha256: run.routes.native.launch_contract_sha256.clone(),
        boot_payload_sha256: run.routes.native.boot_payload_sha256.clone(),
    })
}

fn validate_stored(stored: &Stored, binding: &Binding) -> Result<()> {
    if stored.kind != KIND
        || stored.schema != SCHEMA
        || stored.run_id != binding.run_id
        || stored.target != binding.target
        || stored.run_binding_sha256 != binding.run_binding_sha256
        || stored.launch_contract_sha256 != binding.launch_contract_sha256
        || stored.boot_payload_sha256 != binding.boot_payload_sha256
        || stored.receipt_sha256 != stored_digest(stored)?
        || stored.calls.len() > CALLS.len()
        || match &stored.previous_receipt_sha256 {
            None => !stored.calls.is_empty(),
            Some(previous) => stored.calls.is_empty() || !sha256_text(previous),
        }
    {
        return Err(changed(
            "the native dispatch ledger differs from its retained run binding",
        ));
    }
    let mut saw_intent = false;
    for (index, record) in stored.calls.iter().enumerate() {
        if record.call() != CALLS[index] || saw_intent {
            return Err(format_error(
                "the native dispatch ledger is not a canonical completed prefix",
            ));
        }
        validate_intent(record.intent(), binding)?;
        match record {
            StoredCall::Intent { .. } => saw_intent = true,
            StoredCall::Complete { receipt } => validate_receipt(receipt, binding)?,
        }
    }
    Ok(())
}

fn validate_intent(intent: &CallIntent, binding: &Binding) -> Result<()> {
    if intent.launch_contract_sha256 != binding.launch_contract_sha256
        || intent.boot_payload_sha256 != binding.boot_payload_sha256
        || intent.call_budget != 1
        || intent.timeout_milliseconds == 0
    {
        return Err(changed(
            "the native call intent differs from its retained launch binding",
        ));
    }
    Ok(())
}

fn validate_receipt(receipt: &CallReceipt, binding: &Binding) -> Result<()> {
    validate_intent(&receipt.intent, binding)?;
    let valid_outcome = match receipt.intent.call {
        NativeCall::SendRamdisk | NativeCall::SendDevicetree | NativeCall::SendKernelcache => {
            receipt.outcome == CallOutcome::Transferred
        }
        NativeCall::SetBlue | NativeCall::CommitRamdisk | NativeCall::CommitDevicetree => {
            receipt.outcome == CallOutcome::Acknowledged
        }
        NativeCall::DrainConsole => receipt.outcome == CallOutcome::ConsoleEmpty,
        NativeCall::Bootx => matches!(
            receipt.outcome,
            CallOutcome::BootxAcknowledged | CallOutcome::BootxTransportUnknown
        ),
    };
    let valid_time = if receipt.intent.call == NativeCall::Bootx {
        receipt.dispatched_at_unix.is_some()
    } else {
        receipt.dispatched_at_unix.is_none()
    };
    if !valid_outcome || !valid_time {
        return Err(format_error("the native call terminal evidence is invalid"));
    }
    Ok(())
}

fn encode(stored: &mut Stored, binding: &Binding) -> Result<Vec<u8>> {
    stored.receipt_sha256 = stored_digest(stored)?;
    validate_stored(stored, binding)?;
    canonical_bytes(
        &serde_json::to_value(stored).map_err(|error| {
            format_error(format!("cannot encode native dispatch ledger: {error}"))
        })?,
    )
}

fn decode(bytes: &[u8], binding: &Binding) -> Result<Stored> {
    let stored: Stored = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!(
            "the native dispatch ledger is invalid JSON: {error}"
        ))
    })?;
    validate_stored(&stored, binding)?;
    let canonical = canonical_bytes(&serde_json::to_value(&stored).map_err(|error| {
        format_error(format!("cannot encode native dispatch ledger: {error}"))
    })?)?;
    if canonical != bytes {
        return Err(format_error(
            "the native dispatch ledger is not canonical JSON",
        ));
    }
    Ok(stored)
}

fn stored_digest(stored: &Stored) -> Result<String> {
    let mut value = serde_json::to_value(stored)
        .map_err(|error| format_error(format!("cannot digest native dispatch ledger: {error}")))?;
    value
        .as_object_mut()
        .expect("native dispatch ledger object")
        .remove("receipt_sha256");
    Ok(sha256(&canonical_bytes(&value)?))
}

fn anchor_for(stored: &Stored) -> Result<Anchor> {
    let mut anchor = Anchor {
        kind: ANCHOR_KIND.into(),
        schema: SCHEMA,
        run_id: stored.run_id.clone(),
        run_binding_sha256: stored.run_binding_sha256.clone(),
        ledger_receipt_sha256: stored.receipt_sha256.clone(),
        previous_ledger_receipt_sha256: stored.previous_receipt_sha256.clone(),
        receipt_sha256: String::new(),
    };
    anchor.receipt_sha256 = anchor_digest(&anchor)?;
    Ok(anchor)
}

fn anchor_digest(anchor: &Anchor) -> Result<String> {
    let mut value = serde_json::to_value(anchor)
        .map_err(|error| format_error(format!("cannot digest native ledger anchor: {error}")))?;
    value
        .as_object_mut()
        .expect("native dispatch ledger anchor object")
        .remove("receipt_sha256");
    Ok(sha256(&canonical_bytes(&value)?))
}

fn encode_anchor(anchor: &Anchor) -> Result<Vec<u8>> {
    if anchor.receipt_sha256 != anchor_digest(anchor)? {
        return Err(format_error(
            "the native dispatch ledger anchor digest is invalid",
        ));
    }
    canonical_bytes(
        &serde_json::to_value(anchor).map_err(|error| {
            format_error(format!("cannot encode native ledger anchor: {error}"))
        })?,
    )
}

fn decode_anchor(bytes: &[u8]) -> Result<Anchor> {
    let anchor: Anchor = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!(
            "the native dispatch ledger anchor is invalid JSON: {error}"
        ))
    })?;
    if encode_anchor(&anchor)? != bytes {
        return Err(format_error(
            "the native dispatch ledger anchor is not canonical JSON",
        ));
    }
    Ok(anchor)
}

fn validate_anchor(anchor: &Anchor, binding: &Binding) -> Result<()> {
    if anchor.kind != ANCHOR_KIND
        || anchor.schema != SCHEMA
        || anchor.run_id != binding.run_id
        || anchor.run_binding_sha256 != binding.run_binding_sha256
        || !sha256_text(&anchor.ledger_receipt_sha256)
        || anchor
            .previous_ledger_receipt_sha256
            .as_deref()
            .is_some_and(|previous| !sha256_text(previous))
        || anchor.receipt_sha256 != anchor_digest(anchor)?
    {
        return Err(changed(
            "the native dispatch ledger anchor differs from its run binding",
        ));
    }
    Ok(())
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

fn reconcile_anchor(
    directory: &File,
    path: &Path,
    binding: &Binding,
    stored: &Stored,
    allow_initial_anchor: bool,
) -> Result<()> {
    let expected = anchor_for(stored)?;
    match open_at(directory, ANCHOR, libc::O_RDONLY) {
        Ok(_) => {
            let found = decode_anchor(&read_bounded(directory, path, ANCHOR)?)?;
            validate_anchor(&found, binding)?;
            if found == expected {
                return Ok(());
            }
            if stored.previous_receipt_sha256.as_deref()
                == Some(found.ledger_receipt_sha256.as_str())
            {
                return publish_anchor(directory, path, &expected);
            }
            Err(changed(
                "the native dispatch ledger was rolled back or has another anchor",
            ))
        }
        Err(error)
            if error.kind() == ErrorKind::NotFound
                && allow_initial_anchor
                && stored.calls.is_empty()
                && stored.previous_receipt_sha256.is_none() =>
        {
            publish_anchor(directory, path, &expected)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Err(refused(
            "the native dispatch ledger has no durable high-water anchor",
        )),
        Err(error) => Err(Error::from(error).context(path.join(ANCHOR).display())),
    }
}

fn publish_anchor(directory: &File, path: &Path, anchor: &Anchor) -> Result<()> {
    let bytes = encode_anchor(anchor)?;
    let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = format!(
        ".native-dispatch-ledger-anchor-repair.{}.{}.tmp",
        std::process::id(),
        sequence
    );
    let result = (|| {
        let display = path.join(&temporary);
        let mut file = create_private(directory, path, &temporary)?;
        file.write_all(&bytes).context(display.display())?;
        file.sync_all().context(display.display())?;
        validate_private_file(directory, path, &temporary, &file, bytes.len() as u64)?;
        rename_at(directory, &temporary, ANCHOR).context(path.join(ANCHOR).display())?;
        sync_dir(directory, path)?;
        let durable = read_bounded(directory, path, ANCHOR)?;
        if durable != bytes || decode_anchor(&durable)? != *anchor {
            return Err(format_error(
                "the repaired native dispatch ledger anchor changed",
            ));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = unlink_at(directory, &temporary);
    }
    result
}

fn read_bounded(directory: &File, path: &Path, name: &str) -> Result<Vec<u8>> {
    let display = path.join(name);
    let mut file = open_private(directory, path, name, false)?;
    let length = file.metadata().context(display.display())?.len();
    if length == 0 || length > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the native dispatch ledger has an invalid size",
        ));
    }
    validate_private_file(directory, path, name, &file, length)?;
    let mut bytes = Vec::with_capacity(length as usize);
    Read::by_ref(&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(display.display())?;
    if bytes.len() as u64 != length {
        return Err(format_error(
            "the native dispatch ledger changed while it was read",
        ));
    }
    validate_private_file(directory, path, name, &file, length)?;
    Ok(bytes)
}

fn open_lock(directory: &File, path: &Path) -> Result<File> {
    let display = path.join(LOCK);
    let (file, created) = match create_private(directory, path, LOCK) {
        Ok(file) => (file, true),
        Err(error)
            if error.code == Code::Io && open_at(directory, LOCK, libc::O_RDONLY).is_ok() =>
        {
            (open_private(directory, path, LOCK, true)?, false)
        }
        Err(error) => return Err(error),
    };
    if created {
        file.sync_all().context(display.display())?;
        sync_dir(directory, path)?;
    }
    validate_private_file(directory, path, LOCK, &file, 0)?;
    match file.try_lock() {
        Ok(()) => {
            validate_private_file(directory, path, LOCK, &file, 0)?;
            Ok(file)
        }
        Err(fs::TryLockError::WouldBlock) => Err(Error::new(
            Code::Locked,
            "another process holds the native dispatch ledger",
        )),
        Err(fs::TryLockError::Error(error)) => Err(Error::from(error).context(display.display())),
    }
}

fn create_private(directory: &File, path: &Path, name: &str) -> Result<File> {
    let file = open_at(directory, name, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL)
        .context(path.join(name).display())?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .context(path.join(name).display())?;
    Ok(file)
}

fn open_private(directory: &File, path: &Path, name: &str, write: bool) -> Result<File> {
    open_at(
        directory,
        name,
        if write { libc::O_RDWR } else { libc::O_RDONLY },
    )
    .context(path.join(name).display())
}

fn open_directory(path: &Path) -> Result<File> {
    if !path.is_absolute()
        || path.components().any(|component| {
            !matches!(
                component,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
    {
        return Err(format_error(
            "the native dispatch run directory is not an absolute canonical path",
        ));
    }
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW);
    options.open(path).context(path.display())
}

fn validate_directory_identity(path: &Path, directory: &File) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    let opened = directory.metadata().context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o700
        || !same_file(&metadata, &opened)
    {
        return Err(format_error(
            "the native dispatch run directory identity changed",
        ));
    }
    Ok(())
}

fn validate_private_file(
    directory: &File,
    path: &Path,
    name: &str,
    file: &File,
    length: u64,
) -> Result<()> {
    let display = path.join(name);
    let named_file = open_at(directory, name, libc::O_RDONLY).context(display.display())?;
    let named = named_file.metadata().context(display.display())?;
    let opened = file.metadata().context(display.display())?;
    if !named.file_type().is_file()
        || named.uid() != effective_uid()
        || named.mode() & 0o7777 != 0o600
        || named.nlink() != 1
        || named.len() != length
        || !same_file(&named, &opened)
    {
        return Err(format_error(
            "the native dispatch ledger file is not private",
        ));
    }
    Ok(())
}

fn open_at(directory: &File, name: &str, flags: libc::c_int) -> std::io::Result<File> {
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "file name contains NUL"))?;
    // SAFETY: `name` is NUL-terminated, the directory descriptor remains
    // open, and a successful descriptor is transferred into `File` once.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600,
        )
    };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh descriptor owned by this function.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

fn rename_at(directory: &File, source: &str, destination: &str) -> std::io::Result<()> {
    let source = std::ffi::CString::new(source.as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "file name contains NUL"))?;
    let destination = std::ffi::CString::new(destination.as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "file name contains NUL"))?;
    // SAFETY: both names are NUL-terminated and the directory remains open.
    let result = unsafe {
        libc::renameat(
            directory.as_raw_fd(),
            source.as_ptr(),
            directory.as_raw_fd(),
            destination.as_ptr(),
        )
    };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn unlink_at(directory: &File, name: &str) -> std::io::Result<()> {
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "file name contains NUL"))?;
    // SAFETY: `name` is NUL-terminated and the directory remains open.
    let result = unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn sync_dir(directory: &File, path: &Path) -> Result<()> {
    directory.sync_all().context(path.display())
}

fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn call_index(call: NativeCall) -> usize {
    CALLS
        .iter()
        .position(|candidate| *candidate == call)
        .expect("every native call is in the canonical inventory")
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && [8, 13, 18, 23]
            .iter()
            .all(|index| value.as_bytes().get(*index) == Some(&b'-'))
        && value.as_bytes().get(14) == Some(&b'4')
        && value
            .as_bytes()
            .get(19)
            .is_some_and(|byte| matches!(byte, b'8' | b'9' | b'a' | b'b'))
        && value.bytes().enumerate().all(|(index, byte)| {
            matches!(index, 8 | 13 | 18 | 23)
                || byte.is_ascii_digit()
                || (b'a'..=b'f').contains(&byte)
        })
}

fn sha256_text(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message)
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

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

    fn binding() -> Binding {
        Binding {
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: target(),
            run_binding_sha256: C.into(),
            launch_contract_sha256: A.into(),
            boot_payload_sha256: B.into(),
        }
    }

    fn directory() -> tempfile::TempDir {
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
        temporary
    }

    fn intent(call: NativeCall) -> CallIntent {
        CallIntent {
            launch_contract_sha256: A.into(),
            boot_payload_sha256: B.into(),
            call,
            call_budget: 1,
            member: None,
            command: matches!(
                call,
                NativeCall::SetBlue
                    | NativeCall::CommitRamdisk
                    | NativeCall::CommitDevicetree
                    | NativeCall::Bootx
            )
            .then(|| "command".into()),
            timeout_milliseconds: 1_000,
        }
    }

    fn receipt(call: NativeCall) -> CallReceipt {
        CallReceipt {
            intent: intent(call),
            outcome: match call {
                NativeCall::SetBlue | NativeCall::CommitRamdisk | NativeCall::CommitDevicetree => {
                    CallOutcome::Acknowledged
                }
                NativeCall::SendRamdisk
                | NativeCall::SendDevicetree
                | NativeCall::SendKernelcache => CallOutcome::Transferred,
                NativeCall::DrainConsole => CallOutcome::ConsoleEmpty,
                NativeCall::Bootx => CallOutcome::BootxTransportUnknown,
            },
            dispatched_at_unix: (call == NativeCall::Bootx).then_some(1_800_000_000),
        }
    }

    fn open(path: &Path) -> Store {
        Store::open_bound(path, binding(), true).unwrap()
    }

    fn complete(store: &mut Store, call: NativeCall) {
        store.begin(&intent(call)).unwrap();
        store.finish(&receipt(call)).unwrap();
    }

    fn fifo(path: &Path) {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `path` is NUL-terminated and points to a writable test path.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn persists_one_canonical_prefix_and_reopens_every_receipt() {
        let temporary = directory();
        let mut store = open(temporary.path());
        let initial = store.receipt_sha256().unwrap().to_owned();
        for call in CALLS {
            assert_eq!(store.state(call).unwrap(), CallState::Fresh);
        }
        for call in CALLS {
            complete(&mut store, call);
        }
        assert_ne!(store.receipt_sha256().unwrap(), initial);
        let binding_sha256 = store.binding_sha256().unwrap().to_owned();
        drop(store);

        let mut reopened = open(temporary.path());
        assert_eq!(reopened.binding_sha256().unwrap(), binding_sha256);
        for call in CALLS {
            assert_eq!(
                reopened.state(call).unwrap(),
                CallState::Complete(receipt(call))
            );
        }
        reopened.finish(&receipt(NativeCall::Bootx)).unwrap();
    }

    #[test]
    fn reopened_intent_has_no_completion_or_replay_authority() {
        let temporary = directory();
        let mut store = open(temporary.path());
        store.begin(&intent(NativeCall::SetBlue)).unwrap();
        drop(store);

        let mut reopened = open(temporary.path());
        assert_eq!(
            reopened.state(NativeCall::SetBlue).unwrap(),
            CallState::Intent(intent(NativeCall::SetBlue))
        );
        assert_eq!(
            reopened
                .begin(&intent(NativeCall::SetBlue))
                .unwrap_err()
                .code,
            Code::Format
        );
        assert_eq!(
            reopened
                .finish(&receipt(NativeCall::SetBlue))
                .unwrap_err()
                .code,
            Code::Refused
        );
        assert_eq!(
            reopened
                .begin(&intent(NativeCall::SendRamdisk))
                .unwrap_err()
                .code,
            Code::Format
        );
    }

    #[test]
    fn begin_crash_prefix_is_absent_or_an_uncertain_intent() {
        for stage in [
            PersistStage::TempFsync,
            PersistStage::Rename,
            PersistStage::DirectoryFsync,
            PersistStage::Readback,
            PersistStage::AnchorTempFsync,
            PersistStage::AnchorRename,
            PersistStage::AnchorDirectoryFsync,
            PersistStage::AnchorReadback,
        ] {
            let temporary = directory();
            let mut store = open(temporary.path());
            store.persist_failure = Some(stage);
            assert!(store.begin(&intent(NativeCall::SetBlue)).is_err());
            assert_eq!(store.receipt_sha256().unwrap_err().code, Code::Refused);
            assert_eq!(
                store.state(NativeCall::SetBlue).unwrap_err().code,
                Code::Refused
            );
            drop(store);

            let mut reopened = open(temporary.path());
            let state = reopened.state(NativeCall::SetBlue).unwrap();
            if stage == PersistStage::TempFsync {
                assert_eq!(state, CallState::Fresh);
            } else {
                assert_eq!(state, CallState::Intent(intent(NativeCall::SetBlue)));
                assert_eq!(
                    reopened
                        .finish(&receipt(NativeCall::SetBlue))
                        .unwrap_err()
                        .code,
                    Code::Refused
                );
            }
        }
    }

    #[test]
    fn finish_crash_prefix_retains_intent_or_exact_terminal() {
        for stage in [
            PersistStage::TempFsync,
            PersistStage::Rename,
            PersistStage::DirectoryFsync,
            PersistStage::Readback,
            PersistStage::AnchorTempFsync,
            PersistStage::AnchorRename,
            PersistStage::AnchorDirectoryFsync,
            PersistStage::AnchorReadback,
        ] {
            let temporary = directory();
            let mut store = open(temporary.path());
            store.begin(&intent(NativeCall::SetBlue)).unwrap();
            store.persist_failure = Some(stage);
            assert!(store.finish(&receipt(NativeCall::SetBlue)).is_err());
            assert_eq!(store.receipt_sha256().unwrap_err().code, Code::Refused);
            drop(store);

            let mut reopened = open(temporary.path());
            let state = reopened.state(NativeCall::SetBlue).unwrap();
            assert!(matches!(
                state,
                CallState::Intent(_) | CallState::Complete(_)
            ));
            if let CallState::Intent(_) = state {
                assert_eq!(
                    reopened
                        .finish(&receipt(NativeCall::SetBlue))
                        .unwrap_err()
                        .code,
                    Code::Refused
                );
            }
        }
    }

    #[test]
    fn tampering_noncanonical_json_and_binding_swaps_are_rejected() {
        let temporary = directory();
        let mut store = open(temporary.path());
        complete(&mut store, NativeCall::SetBlue);
        drop(store);
        let path = temporary.path().join(LEDGER);
        let original = fs::read(&path).unwrap();

        let mut changed = binding();
        changed.boot_payload_sha256 = C.into();
        assert_eq!(
            Store::open_bound(temporary.path(), changed, true)
                .err()
                .unwrap()
                .code,
            Code::DeviceChanged
        );

        let value: Value = serde_json::from_slice(&original).unwrap();
        fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        assert_eq!(
            Store::open_bound(temporary.path(), binding(), true)
                .err()
                .unwrap()
                .code,
            Code::Format
        );
        fs::write(&path, &original).unwrap();

        let mut corrupt = original.clone();
        let at = corrupt.iter().position(|byte| *byte == b'a').unwrap();
        corrupt[at] = b'b';
        fs::write(&path, corrupt).unwrap();
        assert!(Store::open_bound(temporary.path(), binding(), true).is_err());
    }

    #[test]
    fn out_of_order_records_symlinks_hardlinks_and_modes_are_rejected() {
        let temporary = directory();
        let mut store = open(temporary.path());
        complete(&mut store, NativeCall::SetBlue);
        drop(store);
        let path = temporary.path().join(LEDGER);
        let original = fs::read(&path).unwrap();
        let mut stored: Stored = serde_json::from_slice(&original).unwrap();
        stored.calls.push(StoredCall::Complete {
            receipt: receipt(NativeCall::SendDevicetree),
        });
        stored.receipt_sha256 = stored_digest(&stored).unwrap();
        fs::write(
            &path,
            canonical_bytes(&serde_json::to_value(&stored).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            Store::open_bound(temporary.path(), binding(), true)
                .err()
                .unwrap()
                .code,
            Code::Format
        );

        fs::write(&path, &original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Store::open_bound(temporary.path(), binding(), true).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let alias = temporary.path().join("ledger-alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(Store::open_bound(temporary.path(), binding(), true).is_err());
        fs::remove_file(alias).unwrap();

        fs::remove_file(&path).unwrap();
        symlink("another-ledger", &path).unwrap();
        assert!(Store::open_bound(temporary.path(), binding(), true).is_err());
    }

    #[test]
    fn live_lock_directory_and_ledger_replacements_stop_the_store() {
        let lock_replaced = directory();
        let mut store = open(lock_replaced.path());
        let lock = lock_replaced.path().join(LOCK);
        fs::remove_file(&lock).unwrap();
        fs::write(&lock, []).unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.state(NativeCall::SetBlue).is_err());
        let mut replacement = open(lock_replaced.path());
        assert_eq!(
            replacement.state(NativeCall::SetBlue).unwrap(),
            CallState::Fresh
        );
        drop(replacement);
        drop(store);

        let parent = tempfile::tempdir().unwrap();
        let run = parent.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = open(&run);
        let held = parent.path().join("held-run");
        fs::rename(&run, &held).unwrap();
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(store.state(NativeCall::SetBlue).is_err());
        fs::remove_dir(&run).unwrap();
        fs::rename(&held, &run).unwrap();
        assert_eq!(
            store.state(NativeCall::SetBlue).unwrap_err().code,
            Code::Refused
        );
        drop(store);

        let equal_parent = tempfile::tempdir().unwrap();
        let equal_run = equal_parent.path().join("run");
        fs::create_dir(&equal_run).unwrap();
        fs::set_permissions(&equal_run, fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = open(&equal_run);
        complete(&mut store, NativeCall::SetBlue);
        let equal_held = equal_parent.path().join("held-run");
        fs::rename(&equal_run, &equal_held).unwrap();
        fs::create_dir(&equal_run).unwrap();
        fs::set_permissions(&equal_run, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(store.finish(&receipt(NativeCall::SetBlue)).is_err());
        fs::remove_dir(&equal_run).unwrap();
        fs::rename(&equal_held, &equal_run).unwrap();
        assert_eq!(
            store
                .finish(&receipt(NativeCall::SetBlue))
                .unwrap_err()
                .code,
            Code::Refused
        );

        let ledger_replaced = directory();
        let mut store = open(ledger_replaced.path());
        let path = ledger_replaced.path().join(LEDGER);
        let empty = fs::read(&path).unwrap();
        complete(&mut store, NativeCall::SetBlue);
        let completed = fs::read(&path).unwrap();
        let replacement = ledger_replaced.path().join("replacement-ledger");
        fs::write(&replacement, empty).unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_eq!(
            store.state(NativeCall::SetBlue).unwrap_err().code,
            Code::DeviceChanged
        );
        fs::write(&path, completed).unwrap();
        assert_eq!(
            store.state(NativeCall::SetBlue).unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn external_anchor_rejects_a_valid_older_ledger_after_reopen() {
        let temporary = directory();
        let mut store = open(temporary.path());
        let path = temporary.path().join(LEDGER);
        let older = fs::read(&path).unwrap();
        complete(&mut store, NativeCall::SetBlue);
        drop(store);

        fs::write(&path, older).unwrap();
        assert_eq!(
            Store::open_bound(temporary.path(), binding(), false)
                .err()
                .unwrap()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn ledger_anchor_and_lock_fifos_fail_without_blocking() {
        for name in [LEDGER, ANCHOR, LOCK] {
            let temporary = directory();
            drop(open(temporary.path()));
            let path = temporary.path().join(name);
            fs::remove_file(&path).unwrap();
            fifo(&path);
            let started = std::time::Instant::now();
            assert!(Store::open_bound(temporary.path(), binding(), false).is_err());
            assert!(started.elapsed() < std::time::Duration::from_secs(1));
        }
    }
}
