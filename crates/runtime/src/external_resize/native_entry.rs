//! One-shot direct-iOS entry into the P105 native recovery dispatcher.

use super::entry::{
    self, CallDisposition, CallState, EntryAction, EntryState, HandoffReceipt,
    NativeRecoveryObservation, Store,
};
use super::journal::{MemberReceipt, Operation};
use super::ios_entry::AdmittedIos;
use super::native_dispatch::{
    read_entry_member, CommandOutcome, ConsoleDrainResult, RecoveryTransport, TargetIdentity,
};
use super::native_materialization::Materialization;
use super::native_provider::Provider;
use super::native_transport::Recovery;
use super::transport::{Admission, TransitionOutput, TransitionState, UploadReceipt};
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::session::Session;
use orchard_usb::{Host, Mode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TRANSITION_FILE: &str = "native-entry-transition.json";
const TRANSITION_KIND: &str = "orchard.external-resize-native-entry-transition.v1";
const TRANSITION_SCHEMA: u32 = 1;
const MAX_TRANSITION_RECEIPT: u64 = 32 << 10;
const MAX_DISPATCH: Duration = Duration::from_secs(15 * 60);
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(30);
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    HandoffRequired,
    InspectionRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CableReconnect {
    Confirmed,
}

/// The selected recovery handle keeps the original device session borrowed,
/// which keeps its USB-location lock alive through native dispatch.
pub struct LockedRecovery<'a> {
    _session: &'a mut Session<Host>,
    inner: Recovery,
}

impl RecoveryTransport for LockedRecovery<'_> {
    fn getenv(&mut self, name: &str, timeout: Duration) -> Result<String> {
        self.inner.getenv(name, timeout)
    }

    fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        self.inner.send(payload, timeout)
    }

    fn command(&mut self, command: &str, timeout: Duration) -> Result<CommandOutcome> {
        self.inner.command(command, timeout)
    }

    fn drain_console(
        &mut self,
        contract: &super::native_provider::ConsoleDrain,
    ) -> Result<ConsoleDrainResult> {
        self.inner.drain_console(contract)
    }
}

pub struct Ready<'a> {
    handoff: HandoffReceipt,
    recovery: LockedRecovery<'a>,
}

impl<'a> Ready<'a> {
    pub fn handoff(&self) -> &HandoffReceipt {
        &self.handoff
    }

    pub fn recovery_mut(&mut self) -> &mut LockedRecovery<'a> {
        &mut self.recovery
    }

    pub fn into_parts(self) -> (HandoffReceipt, LockedRecovery<'a>) {
        (self.handoff, self.recovery)
    }
}

trait IosIo {
    fn admit(&mut self, timeout: Duration) -> Result<Admission>;
    fn prepare_stage(&mut self, path: &str, timeout: Duration) -> Result<()>;
    fn upload(
        &mut self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt>;
    fn transition(
        &mut self,
        command: &str,
        marker: &str,
        timeout: Duration,
    ) -> Result<TransitionOutput>;
}

impl IosIo for AdmittedIos {
    fn admit(&mut self, _timeout: Duration) -> Result<Admission> {
        // Construction already proved the live ECID, build and product.
        self.session()?;
        Ok(Admission::Reused)
    }

    fn prepare_stage(&mut self, path: &str, timeout: Duration) -> Result<()> {
        self.with_transport(|transport| transport.prepare_private_stage(path, timeout))
    }

    fn upload(
        &mut self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt> {
        self.with_transport(|transport| transport.upload_exact(path, mode, bytes, timeout))
    }

    fn transition(
        &mut self,
        command: &str,
        marker: &str,
        timeout: Duration,
    ) -> Result<TransitionOutput> {
        self.with_transport(|transport| transport.transition(command, marker, timeout))
    }
}

#[derive(Debug)]
struct Prepared {
    request: entry::NativeKloaderRequest,
    kloader: Vec<u8>,
    payload: Vec<u8>,
    target: Option<TargetIdentity>,
}

/// Stages the exact materialized kloader and raw iBEC, records the one-shot
/// intent, then submits the direct transition once.
pub fn dispatch(
    store: &mut Store,
    provider: &Provider,
    materialization: &Materialization,
    target: &TargetIdentity,
    ios: &mut AdmittedIos,
    timeout: Duration,
) -> Result<Progress> {
    validate_dispatch_timeout(timeout)?;
    validate_target(store, target)?;
    let request = entry::native_kloader_request(store.run_binding())?;
    validate_provider_materialization(store, provider, materialization, target, &request)?;
    let handle = store.start(Operation::NativeProve)?;
    if let Some(progress) = resume(store, handle, &request)? {
        return Ok(progress);
    }
    ensure_transition_absent(store.directory())?;
    let prepared = Prepared {
        target: Some(target.clone()),
        kloader: read_entry_member(materialization, &materialization.inputs.ios_kloader)?,
        payload: read_entry_member(materialization, &materialization.inputs.ibec_raw)?,
        request,
    };
    dispatch_prepared(store, handle, &prepared, ios, timeout, unix_time)
}

fn validate_provider_materialization(
    store: &Store,
    provider: &Provider,
    materialization: &Materialization,
    target: &TargetIdentity,
    request: &entry::NativeKloaderRequest,
) -> Result<()> {
    let description = provider.launch.description();
    let binding = store.run_binding();
    super::native_dispatch::validate_materialization_route(
        provider,
        materialization,
        &binding.routes.native,
        target,
    )?;
    if provider.launch.sha256() != binding.routes.native.launch_contract_sha256
        || materialization.boot_payload_sha256 != binding.routes.native.boot_payload_sha256
        || description.entry.transition_call_budget != 1
        || description.entry.manual_cable_reconnects != 1
        || description.entry.observation_timeout_seconds != OBSERVATION_TIMEOUT.as_secs()
        || description.entry.disconnect_outcome
            != "submission-unknown-reconnect-then-observe-exact-recovery"
        || description.entry.kloader.member != materialization.inputs.ios_kloader.path
        || description.entry.payload.member != materialization.inputs.ibec_raw.path
        || MemberReceipt::from(&materialization.inputs.ios_kloader) != request.kloader
        || MemberReceipt::from(&materialization.inputs.ibec_raw) != request.payload
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native entry inputs differ from the retained provider route",
        ));
    }
    Ok(())
}

fn resume(
    store: &mut Store,
    handle: entry::EntryHandle,
    request: &entry::NativeKloaderRequest,
) -> Result<Option<Progress>> {
    let record = store.record(handle)?;
    match record.state {
        EntryState::InspectionRequired => return Ok(Some(Progress::InspectionRequired)),
        EntryState::HandoffRequired => {
            let evidence = record
                .calls
                .first()
                .and_then(|call| call.evidence_sha256.as_deref())
                .ok_or_else(|| {
                    Error::new(
                        Code::Format,
                        "the native handoff has no transition evidence",
                    )
                })?;
            load_transition(store, request, Some(evidence))?;
            return Ok(Some(Progress::HandoffRequired));
        }
        EntryState::Ready => {
            return Err(Error::new(
                Code::Refused,
                "the native entry is already complete",
            ))
        }
        EntryState::Preparing => {}
    }
    match record.calls.as_slice() {
        [] => Ok(None),
        [call] if call.action == EntryAction::KloaderIbec && call.state == CallState::Observed => {
            let receipt = load_transition(store, request, call.evidence_sha256.as_deref())?;
            let handoff = entry::native_handoff_sha256(request, &receipt.evidence_sha256)?;
            store.handoff_required(handle, &handoff)?;
            Ok(Some(Progress::HandoffRequired))
        }
        [_] => Ok(Some(Progress::InspectionRequired)),
        _ => Err(Error::new(
            Code::Format,
            "the native entry contains more than one transition call",
        )),
    }
}

    fn dispatch_prepared(
    store: &mut Store,
    handle: entry::EntryHandle,
    prepared: &Prepared,
    ios: &mut impl IosIo,
    timeout: Duration,
    clock: fn() -> Result<i64>,
) -> Result<Progress> {
    let deadline = deadline(timeout)?;
    match ios.admit(remaining(deadline)?)? {
        Admission::Opened | Admission::Reused => {}
        Admission::Pinned | Admission::Learned => {
            return Err(Error::new(
                Code::DeviceChanged,
                "the native entry received another SSH transport role",
            ))
        }
    }
    ios.prepare_stage(&prepared.request.remote_stage, remaining(deadline)?)?;
    let kloader = ios.upload(
        &prepared.request.remote_kloader,
        0o700,
        &prepared.kloader,
        remaining(deadline)?,
    )?;
    require_upload(
        &kloader,
        &prepared.request.remote_kloader,
        &prepared.request.kloader,
    )?;
    let payload = ios.upload(
        &prepared.request.remote_payload,
        0o600,
        &prepared.payload,
        remaining(deadline)?,
    )?;
    require_upload(
        &payload,
        &prepared.request.remote_payload,
        &prepared.request.payload,
    )?;
    if store.begin_call(handle, EntryAction::KloaderIbec, &prepared.request.sha256)?
        != CallDisposition::Dispatch
    {
        return Err(Error::new(
            Code::Refused,
            "the native transition intent cannot be dispatched",
        ));
    }
    let submitted_at_unix = clock()?;
    if submitted_at_unix <= 0 {
        let evidence = inspection_digest(&prepared.request.sha256, "invalid-host-clock")?;
        store.inspection_required(handle, &evidence)?;
        return Ok(Progress::InspectionRequired);
    }
    let command = format!(
        "set -eu; test -d {}; test ! -L {}; test -f {}; test ! -L {}; test -f {}; test ! -L {}; printf '{}\\n'; exec {} {}",
        prepared.request.remote_stage,
        prepared.request.remote_stage,
        prepared.request.remote_kloader,
        prepared.request.remote_kloader,
        prepared.request.remote_payload,
        prepared.request.remote_payload,
        prepared.request.marker,
        prepared.request.remote_kloader,
        prepared.request.remote_payload,
    );
    let output = match ios.transition(&command, prepared.request.marker, remaining(deadline)?) {
        Ok(output) => output,
        Err(_) => {
            let evidence = inspection_digest(&prepared.request.sha256, "transport-error")?;
            store.inspection_required(handle, &evidence)?;
            return Ok(Progress::InspectionRequired);
        }
    };
    let mut receipt = TransitionReceipt::new(
        store.binding_sha256(),
        &prepared.request.sha256,
        submitted_at_unix,
        &kloader,
        &payload,
        &output,
    )?;
    receipt.target = prepared.target.clone();
    receipt.evidence_sha256 = transition_digest(&receipt)?;
    persist_transition(store.directory(), &receipt)?;
    if !output.dispatched {
        store.inspection_required(handle, &receipt.evidence_sha256)?;
        return Ok(Progress::InspectionRequired);
    }
    store.observe_call(handle, EntryAction::KloaderIbec, &receipt.evidence_sha256)?;
    let handoff = entry::native_handoff_sha256(&prepared.request, &receipt.evidence_sha256)?;
    store.handoff_required(handle, &handoff)?;
    Ok(Progress::HandoffRequired)
}

fn require_upload(receipt: &UploadReceipt, path: &str, member: &MemberReceipt) -> Result<()> {
    if receipt.path != path
        || receipt.bytes != member.bytes
        || receipt.sha256 != member.sha256
        || receipt.mode != if member.mode == 0o755 { 0o700 } else { 0o600 }
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the staged native entry member differs from its retained receipt",
        ));
    }
    Ok(())
}

/// Observes recovery only after the owner has completed the one required
/// cable reconnect. The returned adapter keeps the device lock borrowed.
pub fn observe<'a>(
    store: &mut Store,
    provider: &Provider,
    target: &TargetIdentity,
    session: &'a mut Session<Host>,
    _confirmation: CableReconnect,
) -> Result<Ready<'a>> {
    validate_target(store, target)?;
    let description = provider.launch.description();
    if provider.launch.sha256() != store.run_binding().routes.native.launch_contract_sha256
        || description.entry.observation_timeout_seconds != OBSERVATION_TIMEOUT.as_secs()
        || description.entry.identity.product != "Apple Mobile Device (Recovery Mode)"
        || description.entry.identity.chip_id != "8942"
        || description.entry.identity.board_id != "0a"
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native recovery observation contract changed",
        ));
    }
    let request = entry::native_kloader_request(store.run_binding())?;
    let handle = store.start(Operation::NativeProve)?;
    if store.record(handle)?.state != EntryState::HandoffRequired {
        return Err(Error::new(
            Code::Refused,
            "the direct iBEC handoff is not waiting for cable reconnection",
        ));
    }
    let transition = load_transition(
        store,
        &request,
        store.record(handle)?.calls[0].evidence_sha256.as_deref(),
    )?;
    let observation_started_at_unix = unix_time()?;
    let device = session
        .wait_for(Mode::Recovery, OBSERVATION_TIMEOUT)?
        .clone();
    let recovery_observed_at_unix = unix_time()?;
    let known = session.identity().clone();
    validate_observed_device(&device, &known, target)?;
    let recovery = session.recovery()?;
    let identity = &description.entry.identity;
    let handoff = seal_observation(
        store,
        handle,
        target,
        &transition,
        observation_started_at_unix,
        recovery_observed_at_unix,
        &identity.product,
        &identity.chip_id,
        &identity.board_id,
    )?;
    Ok(Ready {
        handoff,
        recovery: LockedRecovery {
            _session: session,
            inner: Recovery::new(recovery),
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn seal_observation(
    store: &mut Store,
    handle: entry::EntryHandle,
    target: &TargetIdentity,
    transition: &TransitionReceipt,
    observation_started_at_unix: i64,
    recovery_observed_at_unix: i64,
    product: &str,
    chip_id: &str,
    board_id: &str,
) -> Result<HandoffReceipt> {
    if let Some(existing) = store.record(handle)?.recovery_observation.as_ref() {
        if existing.transition_submitted_at_unix != transition.submitted_at_unix
            || existing.ecid != target.ecid
            || existing.location != target.location
            || existing.serial_number != target.serial_number
            || existing.product != product
            || existing.chip_id != chip_id
            || existing.board_id != board_id
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the retained native recovery observation changed",
            ));
        }
        return store.native_handoff(handle);
    }
    let observation = NativeRecoveryObservation {
        mode: "recovery".into(),
        product: product.into(),
        ecid: target.ecid.clone(),
        location: target.location.clone(),
        chip_id: chip_id.into(),
        board_id: board_id.into(),
        serial_number: target.serial_number.clone(),
        transition_submitted_at_unix: transition.submitted_at_unix,
        observation_started_at_unix,
        recovery_observed_at_unix,
        observation_timeout_seconds: OBSERVATION_TIMEOUT.as_secs(),
    };
    store.observe_native_recovery(handle, observation)?;
    store.native_handoff(handle)
}

fn validate_target(store: &Store, target: &TargetIdentity) -> Result<()> {
    let bound = &store.run_binding().target;
    let ecid = u64::from_str_radix(&target.ecid, 16)
        .map_err(|_| Error::new(Code::Format, "the native target ECID is invalid"))?;
    if target.ecid.len() != 16
        || target.location.strip_prefix("0x").is_none_or(|value| {
            value.is_empty()
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        || target.serial_number.is_empty()
        || bound.ecid != format!("0x{ecid:x}")
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native handoff target differs from the retained resize run",
        ));
    }
    Ok(())
}

fn validate_observed_device(
    device: &orchard_usb::Device,
    identity: &orchard_usb::Identity,
    target: &TargetIdentity,
) -> Result<()> {
    let normalized_ecid = identity
        .ecid
        .as_deref()
        .and_then(normalize_hex_16)
        .unwrap_or_default();
    let chip = identity.chip.as_deref().map(str::to_ascii_lowercase);
    let board = identity.board_id.as_deref().map(str::to_ascii_lowercase);
    if device.mode != Mode::Recovery
        || device.product.as_deref() != Some("Apple Mobile Device (Recovery Mode)")
        || device.location != target.location
        || normalized_ecid != target.ecid
        || chip.as_deref() != Some("8942")
        || board.as_deref() != Some("0a")
        || identity.serial_number.as_deref() != Some(target.serial_number.as_str())
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the cable-reconnected recovery device differs from the P105 target",
        ));
    }
    Ok(())
}

fn normalize_hex_16(value: &str) -> Option<String> {
    let hex = value.strip_prefix("0x").unwrap_or(value);
    let number = u64::from_str_radix(hex, 16).ok()?;
    Some(format!("{number:016x}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransitionReceipt {
    kind: String,
    schema: u32,
    binding_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<TargetIdentity>,
    request_sha256: String,
    submitted_at_unix: i64,
    kloader: UploadBinding,
    payload: UploadBinding,
    state: String,
    dispatched: bool,
    stdout_sha256: String,
    stderr_sha256: String,
    evidence_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadBinding {
    path: String,
    bytes: u64,
    mode: u32,
    sha256: String,
}

impl From<&UploadReceipt> for UploadBinding {
    fn from(value: &UploadReceipt) -> Self {
        Self {
            path: value.path.clone(),
            bytes: value.bytes,
            mode: value.mode,
            sha256: value.sha256.clone(),
        }
    }
}

impl TransitionReceipt {
    fn new(
        binding_sha256: &str,
        request_sha256: &str,
        submitted_at_unix: i64,
        kloader: &UploadReceipt,
        payload: &UploadReceipt,
        output: &TransitionOutput,
    ) -> Result<Self> {
        let mut receipt = Self {
            target: None,
            kind: TRANSITION_KIND.into(),
            schema: TRANSITION_SCHEMA,
            binding_sha256: binding_sha256.into(),
            request_sha256: request_sha256.into(),
            submitted_at_unix,
            kloader: kloader.into(),
            payload: payload.into(),
            state: transition_state(output.state).into(),
            dispatched: output.dispatched,
            stdout_sha256: sha256(&output.stdout),
            stderr_sha256: sha256(&output.stderr),
            evidence_sha256: String::new(),
        };
        receipt.evidence_sha256 = transition_digest(&receipt)?;
        Ok(receipt)
    }
}

fn transition_state(state: TransitionState) -> &'static str {
    match state {
        TransitionState::InspectionRequired => "inspection-required",
        TransitionState::Returned => "returned",
        TransitionState::Disconnected => "disconnected",
        TransitionState::Failed => "failed",
        TransitionState::Signaled => "signaled",
        TransitionState::TimedOut => "timed-out",
        TransitionState::InputIncomplete => "input-incomplete",
        TransitionState::OutputLimit => "output-limit",
        TransitionState::PipeHeld => "pipe-held",
    }
}

fn transition_digest(receipt: &TransitionReceipt) -> Result<String> {
    let mut value = serde_json::to_value(receipt)
        .map_err(|_| Error::new(Code::Format, "the native transition cannot be encoded"))?;
    value
        .as_object_mut()
        .expect("transition receipt is an object")
        .remove("evidence_sha256");
    digest_value(value)
}

fn inspection_digest(request_sha256: &str, reason: &str) -> Result<String> {
    digest_value(serde_json::json!({
        "kind": "orchard.external-resize-native-entry-inspection.v1",
        "reason": reason,
        "request_sha256": request_sha256,
        "schema": 1,
    }))
}

fn persist_transition(directory: &Path, receipt: &TransitionReceipt) -> Result<()> {
    validate_transition(receipt)?;
    let destination = directory.join(TRANSITION_FILE);
    match fs::symlink_metadata(&destination) {
        Ok(_) => {
            if read_transition_file(&destination)? != *receipt {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the retained native transition evidence changed",
                ));
            }
            File::open(directory)
                .and_then(|file| file.sync_all())
                .context(directory.display())?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
            let temporary = directory.join(format!(
                ".{TRANSITION_FILE}.{}.{}.tmp",
                std::process::id(),
                sequence
            ));
            let result = (|| {
                let bytes = encode_transition(receipt)?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&temporary)
                    .context(temporary.display())?;
                file.write_all(&bytes).context(temporary.display())?;
                file.sync_all().context(temporary.display())?;
                fs::hard_link(&temporary, &destination).context(destination.display())?;
                fs::remove_file(&temporary).context(temporary.display())?;
                File::open(directory)
                    .and_then(|file| file.sync_all())
                    .context(directory.display())?;
                if read_transition_file(&destination)? != *receipt {
                    return Err(Error::new(
                        Code::DeviceChanged,
                        "the published native transition evidence changed",
                    ));
                }
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            result
        }
        Err(error) => Err(Error::from(error).context(destination.display())),
    }
}

fn load_transition(
    store: &Store,
    request: &entry::NativeKloaderRequest,
    evidence_sha256: Option<&str>,
) -> Result<TransitionReceipt> {
    let receipt = read_transition_file(&store.directory().join(TRANSITION_FILE))?;
    if receipt.binding_sha256 != store.binding_sha256()
        || receipt.request_sha256 != request.sha256
        || evidence_sha256 != Some(receipt.evidence_sha256.as_str())
        || receipt.kloader.path != request.remote_kloader
        || receipt.kloader.bytes != request.kloader.bytes
        || receipt.kloader.mode != 0o700
        || receipt.kloader.sha256 != request.kloader.sha256
        || receipt.payload.path != request.remote_payload
        || receipt.payload.bytes != request.payload.bytes
        || receipt.payload.mode != 0o600
        || receipt.payload.sha256 != request.payload.sha256
        || !receipt.dispatched
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the retained native transition differs from the entry ledger",
        ));
    }
    if let Some(target) = &receipt.target { validate_target(store, target)?; }
    Ok(receipt)
}

/// Reopen an already-observed direct iBEC transition without an iOS session
/// and without granting another kloader dispatch.
pub(crate) fn resume_handoff(store: &mut Store) -> Result<(Progress, TargetIdentity)> {
    let request = entry::native_kloader_request(store.run_binding())?;
    let handle = store.start(Operation::NativeProve)?;
    let progress = resume(store, handle, &request)?
        .ok_or_else(|| Error::new(Code::Refused, "native entry has no submitted transition"))?;
    let receipt = load_transition(store, &request, store.record(handle)?.calls
        .first().and_then(|call| call.evidence_sha256.as_deref()))?;
    let target = receipt.target.ok_or_else(|| Error::new(Code::Refused, "legacy native entry did not retain its target observation"))?;
    Ok((progress, target))
}

fn ensure_transition_absent(directory: &Path) -> Result<()> {
    match fs::symlink_metadata(directory.join(TRANSITION_FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(Error::new(
            Code::DeviceChanged,
            "native transition evidence exists before its durable intent",
        )),
        Err(error) => Err(Error::from(error).context(directory.display())),
    }
}

fn read_transition_file(path: &Path) -> Result<TransitionReceipt> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    if !metadata.file_type().is_file()
        || metadata.permissions().mode() & 0o7777 != 0o600
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.len() == 0
        || metadata.len() > MAX_TRANSITION_RECEIPT
    {
        return Err(Error::new(
            Code::Format,
            "the native transition receipt is not a protected regular file",
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_TRANSITION_RECEIPT + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    let named = fs::symlink_metadata(path).context(path.display())?;
    if bytes.len() as u64 != metadata.len()
        || !named.file_type().is_file()
        || named.dev() != metadata.dev()
        || named.ino() != metadata.ino()
        || named.nlink() != 1
        || named.file_type().is_symlink()
        || named.len() != metadata.len()
        || named.permissions().mode() & 0o7777 != 0o600
        || named.uid() != unsafe { libc::geteuid() }
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native transition receipt changed while it was read",
        ));
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        Error::new(
            Code::Format,
            "the native transition receipt is invalid JSON",
        )
    })?;
    let canonical = serde_json::to_vec(&canonical_value(value.clone()))
        .map_err(|_| Error::new(Code::Format, "the native transition receipt is invalid"))?;
    if canonical != bytes {
        return Err(Error::new(
            Code::Format,
            "the native transition receipt is not canonical JSON",
        ));
    }
    let receipt: TransitionReceipt = serde_json::from_value(value)
        .map_err(|_| Error::new(Code::Format, "the native transition fields are invalid"))?;
    validate_transition(&receipt)?;
    Ok(receipt)
}

fn validate_transition(receipt: &TransitionReceipt) -> Result<()> {
    if receipt.kind != TRANSITION_KIND
        || receipt.schema != TRANSITION_SCHEMA
        || receipt.submitted_at_unix <= 0
        || !sha256_text(&receipt.binding_sha256)
        || !sha256_text(&receipt.request_sha256)
        || !sha256_text(&receipt.stdout_sha256)
        || !sha256_text(&receipt.stderr_sha256)
        || !sha256_text(&receipt.evidence_sha256)
        || !matches!(
            receipt.state.as_str(),
            "inspection-required"
                | "returned"
                | "disconnected"
                | "failed"
                | "signaled"
                | "timed-out"
                | "input-incomplete"
                | "output-limit"
                | "pipe-held"
        )
        || receipt.dispatched == (receipt.state == "inspection-required")
        || receipt.evidence_sha256 != transition_digest(receipt)?
    {
        return Err(Error::new(
            Code::Format,
            "the native transition receipt is invalid",
        ));
    }
    Ok(())
}

fn sha256_text(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn encode_transition(receipt: &TransitionReceipt) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical_value(serde_json::to_value(receipt).map_err(
        |_| Error::new(Code::Format, "the native transition cannot be encoded"),
    )?))
    .map_err(|_| Error::new(Code::Format, "the native transition cannot be encoded"))
}

fn digest_value(value: Value) -> Result<String> {
    let bytes = serde_json::to_vec(&canonical_value(value))
        .map_err(|_| Error::new(Code::Format, "native entry evidence cannot be encoded"))?;
    Ok(sha256(&bytes))
}

fn canonical_value(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut sorted = Map::new();
            let mut entries: Vec<_> = object.into_iter().collect();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            for (key, value) in entries {
                sorted.insert(key, canonical_value(value));
            }
            Value::Object(sorted)
        }
        Value::Array(values) => Value::Array(values.into_iter().map(canonical_value).collect()),
        value => value,
    }
}

fn validate_dispatch_timeout(timeout: Duration) -> Result<()> {
    if timeout.is_zero() || timeout > MAX_DISPATCH {
        return Err(Error::new(
            Code::InvalidInput,
            "the native iOS dispatch deadline is invalid",
        ));
    }
    Ok(())
}

fn deadline(timeout: Duration) -> Result<Instant> {
    validate_dispatch_timeout(timeout)?;
    Instant::now().checked_add(timeout).ok_or_else(|| {
        Error::new(
            Code::InvalidInput,
            "the native iOS dispatch deadline overflowed",
        )
    })
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| Error::new(Code::Timeout, "the native iOS dispatch deadline expired"))
}

fn unix_time() -> Result<i64> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::new(Code::Io, "the host clock is before the Unix epoch"))?
        .as_secs();
    i64::try_from(seconds)
        .map_err(|_| Error::new(Code::TooLarge, "the host Unix time is too large"))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::super::transport::UploadState;
    use super::*;
    use crate::external_resize::journal::{
        self, ContentReceipt, LinuxRouteBinding, NativeInputsBinding, NativeMaterializationBinding,
        NativePublicKeyBinding, NativeRouteBinding, ProviderBinding, ReleaseBinding, RouteBinding,
        RunBinding, TargetBinding,
    };
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const KLOADER: &str = "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132";
    const IBEC: &str = "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9";

    fn content(name: &str, digest: &str) -> ContentReceipt {
        ContentReceipt {
            url: format!("https://example.test/{name}"),
            bytes: 1,
            sha256: digest.into(),
        }
    }

    fn member(path: &str, bytes: u64, mode: u32, digest: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes,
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
        let mut binding = RunBinding {
            board_data: super::super::journal::test_board_data_binding(),
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: TargetBinding {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                ecid: "0xaaaabbbbccc".into(),
                capacity_bytes: 64_000_000_000,
            },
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
                        materializer: member("bin/materialize-native", 1, 0o755, A),
                        recipe: member("recipe/p105-13G36.json", 1, 0o644, B),
                    },
                    launch_contract_sha256: D.into(),
                    materialization: NativeMaterializationBinding {
                        request: member("materialize-request.json", 1, 0o600, C),
                        manifest: member("MANIFEST.json", 1, 0o600, D),
                        client_public: public_key("orchard-p105-client-123456", A),
                        host_public: public_key("orchard-p105-host-123456", B),
                    },
                    launcher: member("bin/launch-native", 1, 0o755, C),
                    host_key: member("etc/ssh/ssh_host_ed25519_key.pub", 106, 0o644, D),
                    inputs: NativeInputsBinding {
                        ios_kloader: member("inputs/kloader", 52_064, 0o755, KLOADER),
                        ibss_raw: member("inputs/iBSS.raw", 1, 0o644, B),
                        ibec_raw: member("inputs/iBEC.raw", 282_624, 0o644, IBEC),
                        ramdisk: member("inputs/ramdisk.dmg", 1, 0o600, D),
                        devicetree_img3: member("inputs/DeviceTree.img3", 1, 0o644, A),
                        kernelcache_img3: member("inputs/kernelcache.img3", 1, 0o644, B),
                        recovery_marker: member("inputs/recovery-marker.json", 1, 0o644, C),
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
                    devicetree: member("boot/p105.dtb", 1, 0o644, C),
                    storage_fence: member("install/storage-fence", 1, 0o755, D),
                    authorized_keys: member("install/authorized_keys", 1, 0o600, A),
                    authorized_key_blob_sha256: B.into(),
                    boot_payload_sha256: D.into(),
                },
            },
        };
        binding.routes.native.boot_payload_sha256 =
            journal::native_boot_payload_sha256(&binding).unwrap();
        binding
    }

    fn directory() -> (tempfile::TempDir, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let run = temporary.path().join("run");
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(&run).unwrap();
        (temporary, run)
    }

    fn target() -> TargetIdentity {
        TargetIdentity {
            ecid: "00000aaaabbbbccc".into(),
            location: "0x2110000".into(),
            serial_number: "F4KJQ5SNF195".into(),
        }
    }

    fn prepared(store: &Store) -> Prepared {
        Prepared {
            target: None,
            request: entry::native_kloader_request(store.run_binding()).unwrap(),
            kloader: b"test-kloader".to_vec(),
            payload: b"test-ibec".to_vec(),
        }
    }

    fn upload(path: &str, member: &MemberReceipt) -> UploadReceipt {
        UploadReceipt {
            path: path.into(),
            bytes: member.bytes,
            mode: if member.mode == 0o755 { 0o700 } else { 0o600 },
            sha256: member.sha256.clone(),
            state: UploadState::Created,
        }
    }

    fn transition() -> TransitionOutput {
        TransitionOutput {
            state: TransitionState::Disconnected,
            dispatched: true,
            stdout: b"ORCHARD P105 NATIVE IBEC EXEC 1\n".to_vec(),
            stderr: Vec::new(),
        }
    }

    struct FakeIos {
        request: entry::NativeKloaderRequest,
        transitions: usize,
        calls: Vec<String>,
    }

    impl FakeIos {
        fn new(store: &Store) -> Self {
            Self {
                request: entry::native_kloader_request(store.run_binding()).unwrap(),
                transitions: 0,
                calls: Vec::new(),
            }
        }
    }

    impl IosIo for FakeIos {
        fn admit(&mut self, _timeout: Duration) -> Result<Admission> {
            self.calls.push("admit".into());
            Ok(Admission::Reused)
        }

        fn prepare_stage(&mut self, path: &str, _timeout: Duration) -> Result<()> {
            self.calls.push(format!("stage:{path}"));
            Ok(())
        }

        fn upload(
            &mut self,
            path: &str,
            _mode: u32,
            _bytes: &[u8],
            _timeout: Duration,
        ) -> Result<UploadReceipt> {
            self.calls.push(format!("upload:{path}"));
            if path == self.request.remote_kloader {
                Ok(upload(path, &self.request.kloader))
            } else {
                Ok(upload(path, &self.request.payload))
            }
        }

        fn transition(
            &mut self,
            command: &str,
            marker: &str,
            _timeout: Duration,
        ) -> Result<TransitionOutput> {
            self.transitions += 1;
            self.calls.push(format!("transition:{marker}:{command}"));
            Ok(transition())
        }
    }

    fn fixed_time() -> Result<i64> {
        Ok(1_800_000_000)
    }

    #[test]
    fn direct_entry_dispatches_once_and_reopens_at_the_cable_handoff() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let mut prepared = prepared(&store);
        let target = TargetIdentity {
            ecid: "00000aaaabbbbccc".into(),
            location: "0x2110000".into(),
            serial_number: "QUALIFICATION".into(),
        };
        prepared.target = Some(target.clone());
        let mut ios = FakeIos::new(&store);
        assert_eq!(
            dispatch_prepared(
                &mut store,
                handle,
                &prepared,
                &mut ios,
                Duration::from_secs(30),
                fixed_time,
            )
            .unwrap(),
            Progress::HandoffRequired
        );
        assert_eq!(ios.transitions, 1);
        assert!(ios.calls.last().unwrap().contains("test ! -L"));
        drop(store);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        let handle = reopened.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        assert_eq!(
            resume(&mut reopened, handle, &request).unwrap(),
            Some(Progress::HandoffRequired)
        );
        let (progress, reopened_target) = resume_handoff(&mut reopened).unwrap();
        assert_eq!(progress, Progress::HandoffRequired);
        assert_eq!(reopened_target, target);
        assert_eq!(
            resume(&mut reopened, handle, &request).unwrap(),
            Some(Progress::HandoffRequired)
        );
    }

    #[test]
    fn crash_after_intent_requires_inspection_without_a_second_dispatch() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
                .unwrap(),
            CallDisposition::Dispatch
        );
        drop(store);
        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        assert_eq!(
            resume(&mut reopened, handle, &request).unwrap(),
            Some(Progress::InspectionRequired)
        );
    }

    #[test]
    fn crash_after_kloader_submission_stays_inspection_required() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
            .unwrap();
        let receipt = TransitionReceipt::new(
            store.binding_sha256(),
            &request.sha256,
            1_800_000_000,
            &upload(&request.remote_kloader, &request.kloader),
            &upload(&request.remote_payload, &request.payload),
            &transition(),
        )
        .unwrap();
        persist_transition(&run, &receipt).unwrap();
        drop(store);
        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        assert_eq!(
            resume(&mut reopened, handle, &request).unwrap(),
            Some(Progress::InspectionRequired)
        );
    }

    #[test]
    fn observed_submission_resumes_and_seals_exact_recovery_evidence() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
            .unwrap();
        let receipt = TransitionReceipt::new(
            store.binding_sha256(),
            &request.sha256,
            1_800_000_000,
            &upload(&request.remote_kloader, &request.kloader),
            &upload(&request.remote_payload, &request.payload),
            &transition(),
        )
        .unwrap();
        persist_transition(&run, &receipt).unwrap();
        store
            .observe_call(handle, EntryAction::KloaderIbec, &receipt.evidence_sha256)
            .unwrap();
        drop(store);

        let mut reopened = Store::open_or_create(&run, &binding).unwrap();
        assert_eq!(
            resume(&mut reopened, handle, &request).unwrap(),
            Some(Progress::HandoffRequired)
        );
        let handoff = seal_observation(
            &mut reopened,
            handle,
            &target(),
            &receipt,
            1_800_003_600,
            1_800_003_619,
            "Apple Mobile Device (Recovery Mode)",
            "8942",
            "0a",
        )
        .unwrap();
        assert_eq!(handoff.transition_calls(), 1);
        assert_eq!(
            handoff.transition_evidence_sha256(),
            receipt.evidence_sha256
        );
        assert_eq!(
            handoff.recovery().transition_submitted_at_unix,
            1_800_000_000
        );
        drop(reopened);

        let mut resumed = Store::open_or_create(&run, &binding).unwrap();
        let resumed_handoff = seal_observation(
            &mut resumed,
            handle,
            &target(),
            &receipt,
            1_800_003_700,
            1_800_003_719,
            "Apple Mobile Device (Recovery Mode)",
            "8942",
            "0a",
        )
        .unwrap();
        assert_eq!(resumed_handoff, handoff);
    }

    #[test]
    fn target_and_transition_provenance_swaps_are_refused() {
        let (_temporary, run) = directory();
        let binding = binding();
        let mut store = Store::open_or_create(&run, &binding).unwrap();
        let mut swapped_target = target();
        swapped_target.ecid = "00000aaaabbbbccd".into();
        assert_eq!(
            validate_target(&store, &swapped_target).unwrap_err().code,
            Code::DeviceChanged
        );

        let handle = store.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
            .unwrap();
        let mut receipt = TransitionReceipt::new(
            store.binding_sha256(),
            &request.sha256,
            1_800_000_000,
            &upload(&request.remote_kloader, &request.kloader),
            &upload(&request.remote_payload, &request.payload),
            &transition(),
        )
        .unwrap();
        receipt.binding_sha256 = B.into();
        receipt.evidence_sha256 = transition_digest(&receipt).unwrap();
        persist_transition(&run, &receipt).unwrap();
        store
            .observe_call(handle, EntryAction::KloaderIbec, &receipt.evidence_sha256)
            .unwrap();
        assert_eq!(
            load_transition(&store, &request, Some(&receipt.evidence_sha256))
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn reconnect_observation_requires_the_exact_locked_p105_identity() {
        let target = target();
        let device = orchard_usb::Device {
            mode: Mode::Recovery,
            system: None,
            location: target.location.clone(),
            product: Some("Apple Mobile Device (Recovery Mode)".into()),
            identity: orchard_usb::Identity::default(),
        };
        let identity = orchard_usb::Identity {
            ecid: Some("0xaaaabbbbccc".into()),
            chip: Some("8942".into()),
            board_id: Some("0A".into()),
            serial_number: Some(target.serial_number.clone()),
            ..orchard_usb::Identity::default()
        };
        validate_observed_device(&device, &identity, &target).unwrap();

        let mut swapped = device.clone();
        swapped.location = "0x2220000".into();
        assert_eq!(
            validate_observed_device(&swapped, &identity, &target)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn locked_recovery_type_retains_the_session_lifetime() {
        fn handoff_lifetime<'a>(ready: Ready<'a>) -> LockedRecovery<'a> {
            ready.into_parts().1
        }
        let _ = handoff_lifetime;
    }
}
