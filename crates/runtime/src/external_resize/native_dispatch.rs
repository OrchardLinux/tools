//! Typed, replay-safe dispatch for the qualified P105 native recovery route.
//!
//! Device transports stay behind injected traits. The caller owns durable
//! storage for [`CallIntent`] and [`CallReceipt`]. Once an intent exists, this
//! module never repeats that call without a matching completion receipt.
use super::entry::HandoffReceipt;
use super::journal::{
    native_route_boot_payload_sha256, MemberReceipt, NativeRouteBinding, TargetBinding,
};
use super::native_materialization::Materialization;
use super::native_provider::{
    launch_description_sha256, LaunchContract, Member, NativeEndpoint, Provider,
};
use orchard_cache::{Code, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const READY_KIND: &str = "resize-hfs.native-launch-terminal.v2";
const BOOT_RECEIPT_FILE: &str = "native-boot-receipt.json";
const MAX_BOOT_RECEIPT_BYTES: u64 = 1 << 20;
static BOOT_RECEIPT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Identity that remains stable while the device changes USB modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetIdentity {
    /// Sixteen lowercase hexadecimal digits, with leading zeroes.
    pub ecid: String,
    pub location: String,
    pub serial_number: String,
}

/// The canonical identity projection returned by a USB observer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsbIdentity {
    pub mode: String,
    pub product: String,
    pub ecid: Option<String>,
    pub location: String,
    pub chip_id: Option<String>,
    pub board_id: Option<String>,
    pub serial_number: Option<String>,
    pub udid: Option<String>,
}

impl From<&Member> for MemberReceipt {
    fn from(member: &Member) -> Self {
        Self {
            path: member.path.clone(),
            bytes: member.bytes,
            mode: member.mode,
            sha256: member.sha256.clone(),
        }
    }
}

/// Evidence produced by the caller's direct iOS kloader entry ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryProof {
    launch_contract_sha256: String,
    boot_payload_sha256: String,
    entry_ledger_binding_sha256: String,
    entry_ledger_receipt_sha256: String,
    transition_request_sha256: String,
    transition_evidence_sha256: String,
    handoff_sha256: String,
    kloader: MemberReceipt,
    payload: MemberReceipt,
    payload_role: String,
    transition_calls: u32,
}

/// The exact endpoint which must appear before keyed SSH may begin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeEndpointIdentity {
    pub transport: String,
    pub udid: String,
    pub product: String,
    pub port: u16,
    pub location: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Handoff {
    ConfirmBlueScreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    EntryProof,
    RecoveryPreflight,
    SetBlue,
    SendRamdisk,
    CommitRamdisk,
    SendDevicetree,
    CommitDevicetree,
    SendKernelcache,
    DrainConsole,
    Bootx,
    ObserveNative,
    KeyedSsh,
    Ledger,
}

/// One safe stopping point or the completed native identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Ready {
        endpoint: NativeEndpointIdentity,
        receipt: Box<BootReceipt>,
    },
    HandoffRequired {
        handoff: Handoff,
    },
    InspectionRequired {
        phase: Phase,
        reason: &'static str,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Confirmations {
    pub blue_screen_visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NativeCall {
    SetBlue,
    SendRamdisk,
    CommitRamdisk,
    SendDevicetree,
    CommitDevicetree,
    SendKernelcache,
    DrainConsole,
    Bootx,
}

pub(crate) const CALLS: [NativeCall; 8] = [
    NativeCall::SetBlue,
    NativeCall::SendRamdisk,
    NativeCall::CommitRamdisk,
    NativeCall::SendDevicetree,
    NativeCall::CommitDevicetree,
    NativeCall::SendKernelcache,
    NativeCall::DrainConsole,
    NativeCall::Bootx,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallIntent {
    pub launch_contract_sha256: String,
    pub boot_payload_sha256: String,
    pub call: NativeCall,
    pub call_budget: u32,
    pub member: Option<MemberReceipt>,
    pub command: Option<String>,
    pub timeout_milliseconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallOutcome {
    Transferred,
    Acknowledged,
    ConsoleEmpty,
    BootxAcknowledged,
    BootxTransportUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallReceipt {
    pub intent: CallIntent,
    pub outcome: CallOutcome,
    pub dispatched_at_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallState {
    Fresh,
    Intent(CallIntent),
    Complete(CallReceipt),
}

/// Durable state hooks. `begin` must be synced before it returns. `finish`
/// must atomically publish and sync the completion receipt.
pub trait Ledger {
    fn state(&mut self, call: NativeCall) -> Result<CallState>;
    fn begin(&mut self, intent: &CallIntent) -> Result<()>;
    fn finish(&mut self, receipt: &CallReceipt) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutcome {
    Acknowledged,
    TransportDisconnected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkOutcome {
    Complete,
    TimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleDrainResult {
    pub data: Vec<u8>,
    pub bulk: BulkOutcome,
    pub interface_in_ok: bool,
    pub interface_out_ok: bool,
    pub release_ok: bool,
}

pub trait RecoveryTransport {
    fn getenv(&mut self, name: &str, timeout: Duration) -> Result<String>;
    fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<()>;
    fn command(&mut self, command: &str, timeout: Duration) -> Result<CommandOutcome>;
    fn drain_console(
        &mut self,
        contract: &super::native_provider::ConsoleDrain,
    ) -> Result<ConsoleDrainResult>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSshProof {
    pub marker_sha256: String,
    pub host_key_sha256: String,
    pub mounts: Vec<[String; 3]>,
}

pub trait NativeTransport {
    fn unix_time(&mut self) -> Result<i64>;
    fn observe_endpoint(&mut self, timeout: Duration) -> Result<Option<UsbIdentity>>;
    fn keyed_ssh_proof(
        &mut self,
        endpoint: &NativeEndpointIdentity,
        host_public_key: &[u8],
        expected_marker: &[u8],
        timeout: Duration,
    ) -> Result<NativeSshProof>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootReceipt {
    pub kind: String,
    pub schema: u32,
    pub launch_contract_sha256: String,
    pub boot_payload_sha256: String,
    pub entry: EntryProof,
    pub recovery: UsbIdentity,
    pub endpoint: NativeEndpointIdentity,
    pub host_key: MemberReceipt,
    pub marker: MemberReceipt,
    pub bootx_at_unix: i64,
    pub native_observed_at_unix: i64,
    pub keyed_endpoint_at_unix: i64,
    pub mounts: Vec<[String; 3]>,
    pub calls: Vec<CallReceipt>,
    pub receipt_sha256: String,
}

impl BootReceipt {
    pub fn sha256(&self) -> &str {
        &self.receipt_sha256
    }
}

/// Persists the exact completed native boot receipt in an existing owner-only
/// run directory. Repeating this call succeeds only for identical evidence.
pub fn persist_boot_receipt(
    directory: &Path,
    receipt: &BootReceipt,
    provider: &Provider,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
) -> Result<BootReceipt> {
    validate_boot_receipt(receipt, provider, route, target, handoff)?;
    validate_receipt_directory(directory)?;
    let destination = directory.join(BOOT_RECEIPT_FILE);
    match fs::symlink_metadata(&destination) {
        Ok(_) => {
            let stored = open_boot_receipt(directory, provider, route, target, handoff)?;
            if stored != *receipt {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the native boot receipt contains different evidence",
                ));
            }
            sync_receipt_directory(directory)?;
            Ok(stored)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            persist_new_boot_receipt(directory, &destination, receipt)?;
            let stored = open_boot_receipt(directory, provider, route, target, handoff)?;
            if stored != *receipt {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the durable native boot receipt changed",
                ));
            }
            Ok(stored)
        }
        Err(_) => Err(Error::new(
            Code::Io,
            "the native boot receipt path cannot be inspected",
        )),
    }
}

/// Reopens and revalidates a durable native boot receipt against the retained
/// provider, route, target, and sealed direct-iBEC handoff.
pub fn open_boot_receipt(
    directory: &Path,
    provider: &Provider,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
) -> Result<BootReceipt> {
    validate_receipt_directory(directory)?;
    let receipt = decode_boot_receipt(&read_boot_receipt(&directory.join(BOOT_RECEIPT_FILE))?)?;
    validate_boot_receipt(&receipt, provider, route, target, handoff)?;
    Ok(receipt)
}

enum Gate {
    Invoke,
    Done(CallReceipt),
    Inspection(Progress),
}

enum LedgerAudit {
    Ready {
        latest_completed_send: Option<NativeCall>,
    },
    Inspection(Progress),
}

/// Runs until native recovery is proven or one explicit stop is reached.
#[allow(clippy::too_many_arguments)]
pub fn dispatch<L, R, N>(
    provider: &Provider,
    materialization: &Materialization,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
    confirmations: Confirmations,
    ledger: &mut L,
    recovery: &mut R,
    native: &mut N,
) -> Result<Progress>
where
    L: Ledger,
    R: RecoveryTransport,
    N: NativeTransport,
{
    let contract = &provider.launch;
    let (entry, recovery_identity) =
        validate_bindings(provider, materialization, route, target, handoff)?;
    read_member(
        materialization,
        &materialization.inputs.ios_kloader,
        Phase::EntryProof,
    )?;
    read_member(
        materialization,
        &materialization.inputs.ibec_raw,
        Phase::EntryProof,
    )?;
    let latest_completed_send = match audit_ledger(contract, materialization, ledger)? {
        LedgerAudit::Ready {
            latest_completed_send,
        } => latest_completed_send,
        LedgerAudit::Inspection(progress) => return Ok(progress),
    };

    let bootx_intent = intent(contract, materialization, NativeCall::Bootx)?;
    match ledger.state(NativeCall::Bootx) {
        Ok(CallState::Complete(receipt)) => {
            validate_receipt(&receipt, &bootx_intent)?;
            return prove_native_ready(
                contract,
                materialization,
                target,
                &entry,
                recovery_identity,
                receipt,
                ledger,
                native,
            );
        }
        Ok(CallState::Intent(found)) => {
            if found != bootx_intent {
                return Err(Error::new(
                    Code::Format,
                    "the bootx intent differs from this launch",
                ));
            }
            return Ok(inspection(
                Phase::Bootx,
                "a prior bootx call has an uncertain outcome",
            ));
        }
        Ok(CallState::Fresh) => {}
        Err(_) => {
            return Ok(inspection(
                Phase::Ledger,
                "the bootx ledger state needs inspection",
            ))
        }
    }

    require_getenv(
        recovery,
        contract,
        "loadaddr",
        &contract.description().recovery.preflight.loadaddr,
        Phase::RecoveryPreflight,
    )?;
    require_getenv(
        recovery,
        contract,
        "ramdisk-size",
        &contract.description().recovery.preflight.ramdisk_size,
        Phase::RecoveryPreflight,
    )?;

    let blue = intent(contract, materialization, NativeCall::SetBlue)?;
    if let Some(progress) = run_command(
        ledger,
        recovery,
        blue,
        Phase::SetBlue,
        "the blue-screen command needs inspection",
    )? {
        return Ok(progress);
    }
    if !confirmations.blue_screen_visible {
        return Ok(Progress::HandoffRequired {
            handoff: Handoff::ConfirmBlueScreen,
        });
    }

    if let Some(progress) = run_load(
        contract,
        materialization,
        ledger,
        recovery,
        NativeCall::SendRamdisk,
        Some(NativeCall::CommitRamdisk),
        &materialization.inputs.ramdisk,
        0,
        Phase::SendRamdisk,
        Phase::CommitRamdisk,
        latest_completed_send == Some(NativeCall::SendRamdisk),
    )? {
        return Ok(progress);
    }
    if let Some(progress) = run_load(
        contract,
        materialization,
        ledger,
        recovery,
        NativeCall::SendDevicetree,
        Some(NativeCall::CommitDevicetree),
        &materialization.inputs.devicetree_img3,
        1,
        Phase::SendDevicetree,
        Phase::CommitDevicetree,
        latest_completed_send == Some(NativeCall::SendDevicetree),
    )? {
        return Ok(progress);
    }
    if let Some(progress) = run_load(
        contract,
        materialization,
        ledger,
        recovery,
        NativeCall::SendKernelcache,
        None,
        &materialization.inputs.kernelcache_img3,
        2,
        Phase::SendKernelcache,
        Phase::SendKernelcache,
        latest_completed_send == Some(NativeCall::SendKernelcache),
    )? {
        return Ok(progress);
    }

    let drain_intent = intent(contract, materialization, NativeCall::DrainConsole)?;
    match gate(ledger, &drain_intent, Phase::DrainConsole)? {
        Gate::Invoke => {
            let result =
                match recovery.drain_console(&contract.description().recovery.console_drain) {
                    Ok(result) => result,
                    Err(_) => {
                        return Ok(inspection(
                            Phase::DrainConsole,
                            "the bounded console drain needs inspection",
                        ))
                    }
                };
            if !result.data.is_empty()
                || !matches!(result.bulk, BulkOutcome::Complete | BulkOutcome::TimedOut)
                || !result.interface_in_ok
                || !result.interface_out_ok
                || !result.release_ok
            {
                return Ok(inspection(
                    Phase::DrainConsole,
                    "the bounded console drain returned unexpected evidence",
                ));
            }
            let receipt = completed(drain_intent, CallOutcome::ConsoleEmpty, None);
            if ledger.finish(&receipt).is_err() {
                return Ok(inspection(
                    Phase::Ledger,
                    "the console-drain completion receipt needs inspection",
                ));
            }
        }
        Gate::Done(_) => {}
        Gate::Inspection(progress) => return Ok(progress),
    }
    require_getenv(
        recovery,
        contract,
        "loadaddr",
        &contract.description().recovery.final_loadaddr,
        Phase::Bootx,
    )?;

    let bootx_receipt = match gate(ledger, &bootx_intent, Phase::Bootx)? {
        Gate::Invoke => {
            let dispatched_at = match native.unix_time() {
                Ok(value) => value,
                Err(_) => {
                    return Ok(inspection(
                        Phase::Bootx,
                        "the bootx clock evidence needs inspection",
                    ))
                }
            };
            let timeout =
                Duration::from_secs(contract.description().recovery.command_timeout_seconds);
            let outcome =
                match recovery.command(&contract.description().recovery.bootx.command, timeout) {
                    Ok(CommandOutcome::Acknowledged) => CallOutcome::BootxAcknowledged,
                    Ok(CommandOutcome::TransportDisconnected) | Err(_) => {
                        CallOutcome::BootxTransportUnknown
                    }
                };
            let receipt = completed(bootx_intent, outcome, Some(dispatched_at));
            if ledger.finish(&receipt).is_err() {
                return Ok(inspection(
                    Phase::Ledger,
                    "the bootx completion receipt needs inspection",
                ));
            }
            receipt
        }
        Gate::Done(receipt) => receipt,
        Gate::Inspection(progress) => return Ok(progress),
    };
    prove_native_ready(
        contract,
        materialization,
        target,
        &entry,
        recovery_identity,
        bootx_receipt,
        ledger,
        native,
    )
}

/// Revalidates a terminal native launch without reopening the recovery USB
/// command path. The exact durable boot receipt and every completed ledger
/// call must match before endpoint observation or keyed SSH begins.
#[allow(clippy::too_many_arguments)]
pub fn resume_ready<L, N>(
    receipt_directory: &Path,
    provider: &Provider,
    materialization: &Materialization,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
    ledger: &mut L,
    native: &mut N,
) -> Result<Progress>
where
    L: Ledger,
    N: NativeTransport,
{
    validate_bindings(provider, materialization, route, target, handoff)?;
    read_member(
        materialization,
        &materialization.inputs.ios_kloader,
        Phase::EntryProof,
    )?;
    read_member(
        materialization,
        &materialization.inputs.ibec_raw,
        Phase::EntryProof,
    )?;
    let receipt = open_boot_receipt(receipt_directory, provider, route, target, handoff)?;
    match audit_ledger(&provider.launch, materialization, ledger)? {
        LedgerAudit::Ready { .. } => {}
        LedgerAudit::Inspection(progress) => return Ok(progress),
    }
    let calls = match collect_receipts(&provider.launch, materialization, ledger) {
        Ok(calls) => calls,
        Err(_) => {
            return Ok(inspection(
                Phase::Ledger,
                "the terminal native call prefix is incomplete",
            ))
        }
    };
    if calls != receipt.calls {
        return Err(Error::new(
            Code::DeviceChanged,
            "the terminal native ledger differs from its boot receipt",
        ));
    }

    let contract = &provider.launch;
    let endpoint = expected_endpoint(target, &contract.description().native_endpoint);
    let observed = match native.observe_endpoint(Duration::from_secs(
        contract
            .description()
            .native_endpoint
            .observation_timeout_seconds,
    )) {
        Ok(Some(identity)) => identity,
        _ => {
            return Ok(inspection(
                Phase::ObserveNative,
                "the terminal native endpoint needs inspection",
            ))
        }
    };
    if observed != endpoint_usb_identity(&endpoint) {
        return Err(Error::new(
            Code::DeviceChanged,
            "the terminal native endpoint differs from the boot receipt",
        ));
    }
    let host_key = read_member(materialization, &materialization.host_key, Phase::KeyedSsh)?;
    let marker = read_member(
        materialization,
        &materialization.inputs.recovery_marker,
        Phase::KeyedSsh,
    )?;
    let proof = match native.keyed_ssh_proof(
        &endpoint,
        &host_key,
        &marker,
        Duration::from_secs(contract.description().native_endpoint.ssh_timeout_seconds),
    ) {
        Ok(proof) => proof,
        Err(_) => {
            return Ok(inspection(
                Phase::KeyedSsh,
                "the terminal keyed native proof needs inspection",
            ))
        }
    };
    if proof.marker_sha256 != receipt.marker.sha256
        || proof.host_key_sha256 != receipt.host_key.sha256
        || proof.mounts != receipt.mounts
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the terminal keyed native proof differs from the boot receipt",
        ));
    }
    let durable = open_boot_receipt(receipt_directory, provider, route, target, handoff)?;
    if durable != receipt {
        return Err(Error::new(
            Code::DeviceChanged,
            "the terminal native boot receipt changed during resume",
        ));
    }
    Ok(Progress::Ready {
        endpoint,
        receipt: Box::new(durable),
    })
}

#[allow(clippy::too_many_arguments)]
fn prove_native_ready<L: Ledger, N: NativeTransport>(
    contract: &LaunchContract,
    materialization: &Materialization,
    target: &TargetIdentity,
    entry: &EntryProof,
    recovery_identity: UsbIdentity,
    bootx_receipt: CallReceipt,
    ledger: &mut L,
    native: &mut N,
) -> Result<Progress> {
    let bootx_at = bootx_receipt
        .dispatched_at_unix
        .ok_or_else(|| Error::new(Code::Format, "the bootx receipt has no dispatch time"))?;
    let endpoint = expected_endpoint(target, &contract.description().native_endpoint);
    let observed = match native.observe_endpoint(Duration::from_secs(
        contract
            .description()
            .native_endpoint
            .observation_timeout_seconds,
    )) {
        Ok(Some(identity)) => identity,
        _ => {
            return Ok(inspection(
                Phase::ObserveNative,
                "the native endpoint needs inspection",
            ))
        }
    };
    if observed != endpoint_usb_identity(&endpoint) {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native endpoint differs from the provider-bound identity",
        ));
    }
    let observed_at = match native.unix_time() {
        Ok(value) => value,
        Err(_) => {
            return Ok(inspection(
                Phase::ObserveNative,
                "the native observation clock evidence needs inspection",
            ))
        }
    };
    validate_native_observation_window(contract, bootx_at, observed_at)?;
    let host_key = read_member(materialization, &materialization.host_key, Phase::KeyedSsh)?;
    let marker = read_member(
        materialization,
        &materialization.inputs.recovery_marker,
        Phase::KeyedSsh,
    )?;
    let proof = match native.keyed_ssh_proof(
        &endpoint,
        &host_key,
        &marker,
        Duration::from_secs(contract.description().native_endpoint.ssh_timeout_seconds),
    ) {
        Ok(proof) => proof,
        Err(_) => {
            return Ok(inspection(
                Phase::KeyedSsh,
                "the keyed native identity proof needs inspection",
            ))
        }
    };
    let keyed_endpoint_at = match native.unix_time() {
        Ok(value) => value,
        Err(_) => {
            return Ok(inspection(
                Phase::KeyedSsh,
                "the keyed endpoint clock evidence needs inspection",
            ))
        }
    };
    validate_native_proof(
        &proof,
        contract,
        materialization,
        bootx_at,
        observed_at,
        keyed_endpoint_at,
    )?;
    let calls = match collect_receipts(contract, materialization, ledger) {
        Ok(calls) => calls,
        Err(_) => {
            return Ok(inspection(
                Phase::Ledger,
                "the native call receipts need inspection",
            ))
        }
    };
    let mut receipt = BootReceipt {
        kind: READY_KIND.into(),
        schema: 2,
        launch_contract_sha256: contract.sha256().into(),
        boot_payload_sha256: materialization.boot_payload_sha256.clone(),
        entry: entry.clone(),
        recovery: recovery_identity,
        endpoint: endpoint.clone(),
        host_key: (&materialization.host_key).into(),
        marker: (&materialization.inputs.recovery_marker).into(),
        bootx_at_unix: bootx_at,
        native_observed_at_unix: observed_at,
        keyed_endpoint_at_unix: keyed_endpoint_at,
        mounts: proof.mounts,
        calls,
        receipt_sha256: String::new(),
    };
    receipt.receipt_sha256 = boot_receipt_digest(&receipt)?;
    Ok(Progress::Ready {
        endpoint,
        receipt: Box::new(receipt),
    })
}

fn validate_bindings(
    provider: &Provider,
    materialization: &Materialization,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
) -> Result<(EntryProof, UsbIdentity)> {
    let contract = &provider.launch;
    let description = contract.description();
    if description.kind != "resize-hfs.native-launcher-description.v2"
        || description.schema != 2
        || description.automatic_retry
        || description.entry.transition_call_budget != 1
        || description.entry.manual_cable_reconnects != 1
        || description.entry.payload.role != "native-recovery-ibec"
        || description.recovery.bootx.call_budget != 1
        || description.native_endpoint.proof_clock != "host-unix-seconds"
        || description
            .native_endpoint
            .bootx_to_keyed_endpoint_seconds_maximum
            != 300
        || !sha256_text(contract.sha256())
        || !sha256_text(&materialization.boot_payload_sha256)
    {
        return Err(Error::new(
            Code::Format,
            "the provider launch contract is not dispatchable",
        ));
    }
    if launch_description_sha256(description)? != contract.sha256() {
        return Err(Error::new(
            Code::Format,
            "the provider launch contract digest differs from its description",
        ));
    }
    validate_target(target)?;
    validate_materialization_route(provider, materialization, route, target)?;
    let members = &description.input_members;
    if members.ios_kloader != materialization.inputs.ios_kloader.path
        || members.ibss_raw != materialization.inputs.ibss_raw.path
        || members.ibec_raw != materialization.inputs.ibec_raw.path
        || members.ramdisk != materialization.inputs.ramdisk.path
        || members.devicetree_img3 != materialization.inputs.devicetree_img3.path
        || members.kernelcache_img3 != materialization.inputs.kernelcache_img3.path
        || members.recovery_marker != materialization.inputs.recovery_marker.path
        || description.entry.kloader.member != materialization.inputs.ios_kloader.path
        || description.entry.kloader.size != materialization.inputs.ios_kloader.bytes
        || description.entry.kloader.sha256 != materialization.inputs.ios_kloader.sha256
        || description.entry.payload.member != materialization.inputs.ibec_raw.path
        || description.entry.payload.size != materialization.inputs.ibec_raw.bytes
        || description.entry.payload.sha256 != materialization.inputs.ibec_raw.sha256
        || description.native_endpoint.marker_member != materialization.inputs.recovery_marker.path
        || description.recovery.loads.len() != 3
        || description.recovery.loads[0].member != materialization.inputs.ramdisk.path
        || description.recovery.loads[1].member != materialization.inputs.devicetree_img3.path
        || description.recovery.loads[2].member != materialization.inputs.kernelcache_img3.path
        || materialization.host_key.path != "etc/ssh/ssh_host_ed25519_key.pub"
    {
        return Err(Error::new(
            Code::Format,
            "the native materialization differs from the provider launch members",
        ));
    }
    if handoff.launch_contract_sha256() != contract.sha256()
        || handoff.boot_payload_sha256() != materialization.boot_payload_sha256
        || !sha256_text(handoff.entry_ledger_binding_sha256())
        || !sha256_text(handoff.entry_ledger_receipt_sha256())
        || !sha256_text(handoff.transition_request_sha256())
        || !sha256_text(handoff.transition_evidence_sha256())
        || !sha256_text(handoff.handoff_sha256())
        || handoff.kloader() != &MemberReceipt::from(&materialization.inputs.ios_kloader)
        || handoff.payload() != &MemberReceipt::from(&materialization.inputs.ibec_raw)
        || handoff.payload_role() != description.entry.payload.role
        || handoff.transition_calls() != 1
    {
        return Err(Error::new(
            Code::Format,
            "the direct iBEC entry proof differs from this launch",
        ));
    }
    let observed_recovery = handoff.recovery();
    let recovery = UsbIdentity {
        mode: observed_recovery.mode.clone(),
        product: observed_recovery.product.clone(),
        ecid: Some(observed_recovery.ecid.clone()),
        location: observed_recovery.location.clone(),
        chip_id: Some(observed_recovery.chip_id.clone()),
        board_id: Some(observed_recovery.board_id.clone()),
        serial_number: Some(observed_recovery.serial_number.clone()),
        udid: None,
    };
    if recovery != expected_recovery(target, contract) {
        return Err(Error::new(
            Code::DeviceChanged,
            "the recovery handoff differs from the bound P105 target",
        ));
    }
    Ok((sealed_entry_proof(handoff), recovery))
}

fn sealed_entry_proof(handoff: &HandoffReceipt) -> EntryProof {
    EntryProof {
        launch_contract_sha256: handoff.launch_contract_sha256().into(),
        boot_payload_sha256: handoff.boot_payload_sha256().into(),
        entry_ledger_binding_sha256: handoff.entry_ledger_binding_sha256().into(),
        entry_ledger_receipt_sha256: handoff.entry_ledger_receipt_sha256().into(),
        transition_request_sha256: handoff.transition_request_sha256().into(),
        transition_evidence_sha256: handoff.transition_evidence_sha256().into(),
        handoff_sha256: handoff.handoff_sha256().into(),
        kloader: handoff.kloader().clone(),
        payload: handoff.payload().clone(),
        payload_role: handoff.payload_role().into(),
        transition_calls: handoff.transition_calls(),
    }
}

pub(crate) fn validate_materialization_route(
    provider: &Provider,
    materialization: &Materialization,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
) -> Result<()> {
    let contract = &provider.launch;
    let bound_target = bound_target(target)?;
    let index = &materialization.provider_index;
    let archive = &materialization.provider_archive;
    let route_inputs = &route.inputs;
    let material_inputs = &materialization.inputs;
    if materialization.provider_index != provider.index
        || materialization.provider_archive != provider.archive
        || route.name != provider.route
        || route.name != contract.description().route.name
        || route.launch_contract_sha256 != contract.sha256()
        || route.provider.repository != provider.source_repository
        || route.provider.revision != provider.source_revision
        || route.provider.manifest_sha256 != provider.manifest_sha256
        || route.provider.index.url != index.url
        || route.provider.index.bytes != index.bytes
        || route.provider.index.sha256 != index.sha256
        || route.provider.archive.url != archive.url
        || route.provider.archive.bytes != archive.bytes
        || route.provider.archive.sha256 != archive.sha256
        || route.provider.materializer != MemberReceipt::from(&provider.materializer)
        || route.provider.recipe != MemberReceipt::from(&provider.recipe)
        || route.launcher != MemberReceipt::from(&provider.launcher)
        || route.materialization.request.sha256 != materialization.request_sha256
        || route.materialization.manifest.sha256 != materialization.manifest_sha256
        || route.materialization.client_public.sha256 != materialization.client_public_sha256
        || route.materialization.client_public.blob_sha256 != materialization.client_blob_sha256
        || route.materialization.host_public.sha256 != materialization.host_public_sha256
        || route.materialization.host_public.blob_sha256 != materialization.host_public_blob_sha256
        || route.host_key != MemberReceipt::from(&materialization.host_key)
        || route_inputs.ios_kloader != MemberReceipt::from(&material_inputs.ios_kloader)
        || route_inputs.ibss_raw != MemberReceipt::from(&material_inputs.ibss_raw)
        || route_inputs.ibec_raw != MemberReceipt::from(&material_inputs.ibec_raw)
        || route_inputs.ramdisk != MemberReceipt::from(&material_inputs.ramdisk)
        || route_inputs.devicetree_img3 != MemberReceipt::from(&material_inputs.devicetree_img3)
        || route_inputs.kernelcache_img3 != MemberReceipt::from(&material_inputs.kernelcache_img3)
        || route_inputs.recovery_marker != MemberReceipt::from(&material_inputs.recovery_marker)
        || route.boot_payload_sha256 != materialization.boot_payload_sha256
        || native_route_boot_payload_sha256(&bound_target, route)?
            != materialization.boot_payload_sha256
    {
        return Err(Error::new(
            Code::Format,
            "the materialized native payload differs from its retained route",
        ));
    }
    Ok(())
}

fn bound_target(target: &TargetIdentity) -> Result<TargetBinding> {
    let target_ecid = u64::from_str_radix(&target.ecid, 16)
        .map_err(|_| Error::new(Code::Format, "the native target ECID is invalid"))?;
    Ok(TargetBinding {
        board: "p105".into(),
        hardware_model: "p105ap".into(),
        product: "iPad2,5".into(),
        ios_build: "13G36".into(),
        ecid: format!("0x{target_ecid:x}"),
        capacity_bytes: 64_000_000_000,
    })
}

fn validate_boot_receipt(
    receipt: &BootReceipt,
    provider: &Provider,
    route: &NativeRouteBinding,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
) -> Result<()> {
    validate_target(target)?;
    let contract = &provider.launch;
    let bound_target = bound_target(target)?;
    let handoff_recovery = handoff.recovery();
    let sealed_recovery = UsbIdentity {
        mode: handoff_recovery.mode.clone(),
        product: handoff_recovery.product.clone(),
        ecid: Some(handoff_recovery.ecid.clone()),
        location: handoff_recovery.location.clone(),
        chip_id: Some(handoff_recovery.chip_id.clone()),
        board_id: Some(handoff_recovery.board_id.clone()),
        serial_number: Some(handoff_recovery.serial_number.clone()),
        udid: None,
    };
    let expected_endpoint = expected_endpoint(target, &contract.description().native_endpoint);
    if receipt.kind != READY_KIND
        || receipt.schema != 2
        || receipt.launch_contract_sha256 != contract.sha256()
        || receipt.boot_payload_sha256 != route.boot_payload_sha256
        || route.name != provider.route
        || route.launch_contract_sha256 != contract.sha256()
        || route.provider.repository != provider.source_repository
        || route.provider.revision != provider.source_revision
        || route.provider.manifest_sha256 != provider.manifest_sha256
        || route.provider.index.url != provider.index.url
        || route.provider.index.bytes != provider.index.bytes
        || route.provider.index.sha256 != provider.index.sha256
        || route.provider.archive.url != provider.archive.url
        || route.provider.archive.bytes != provider.archive.bytes
        || route.provider.archive.sha256 != provider.archive.sha256
        || native_route_boot_payload_sha256(&bound_target, route)? != route.boot_payload_sha256
        || receipt.entry != sealed_entry_proof(handoff)
        || receipt.recovery != sealed_recovery
        || receipt.recovery != expected_recovery(target, contract)
        || receipt.endpoint != expected_endpoint
        || receipt.host_key != route.host_key
        || receipt.marker != route.inputs.recovery_marker
        || receipt.mounts != contract.description().native_endpoint.mounts
        || receipt.calls.len() != CALLS.len()
    {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt differs from its retained launch",
        ));
    }
    validate_native_observation_window(
        contract,
        receipt.bootx_at_unix,
        receipt.native_observed_at_unix,
    )?;
    let deadline = native_deadline(contract, receipt.bootx_at_unix)?;
    if receipt.keyed_endpoint_at_unix < receipt.native_observed_at_unix
        || receipt.keyed_endpoint_at_unix > deadline
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native boot receipt time window differs from this launch",
        ));
    }
    for (index, call) in CALLS.into_iter().enumerate() {
        let expected = route_intent(contract, route, call);
        validate_receipt(&receipt.calls[index], &expected)?;
    }
    if receipt
        .calls
        .last()
        .and_then(|call| call.dispatched_at_unix)
        != Some(receipt.bootx_at_unix)
        || receipt.receipt_sha256 != boot_receipt_digest(receipt)?
    {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt digest or bootx binding is invalid",
        ));
    }
    Ok(())
}

fn validate_target(target: &TargetIdentity) -> Result<()> {
    let ecid_ok = target.ecid.len() == 16
        && target
            .ecid
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && target.ecid != "0000000000000000";
    let location_ok = target.location.starts_with("0x")
        && target.location.len() > 2
        && target.location[2..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
    if !ecid_ok || !location_ok || target.serial_number.is_empty() {
        return Err(Error::new(
            Code::Format,
            "the native target identity is not canonical",
        ));
    }
    Ok(())
}

fn expected_recovery(target: &TargetIdentity, contract: &LaunchContract) -> UsbIdentity {
    let identity = &contract.description().entry.identity;
    UsbIdentity {
        mode: identity.mode.clone(),
        product: identity.product.clone(),
        ecid: Some(target.ecid.clone()),
        location: target.location.clone(),
        chip_id: Some(identity.chip_id.clone()),
        board_id: Some(identity.board_id.clone()),
        serial_number: Some(target.serial_number.clone()),
        udid: None,
    }
}

fn expected_endpoint(target: &TargetIdentity, contract: &NativeEndpoint) -> NativeEndpointIdentity {
    NativeEndpointIdentity {
        transport: contract.transport.clone(),
        udid: contract.udid.clone(),
        product: contract.product.clone(),
        port: contract.port,
        location: target.location.clone(),
    }
}

fn endpoint_usb_identity(endpoint: &NativeEndpointIdentity) -> UsbIdentity {
    UsbIdentity {
        mode: "normal".into(),
        product: endpoint.product.clone(),
        ecid: None,
        location: endpoint.location.clone(),
        chip_id: None,
        board_id: None,
        serial_number: None,
        udid: Some(endpoint.udid.clone()),
    }
}

fn intent(
    contract: &LaunchContract,
    materialization: &Materialization,
    call: NativeCall,
) -> Result<CallIntent> {
    let recovery = &contract.description().recovery;
    let (member, command, timeout_milliseconds) = match call {
        NativeCall::SetBlue => (
            None,
            Some(recovery.preflight.color_command.clone()),
            recovery.command_timeout_seconds * 1_000,
        ),
        NativeCall::SendRamdisk => (
            Some((&materialization.inputs.ramdisk).into()),
            None,
            recovery.loads[0].send_timeout_seconds * 1_000,
        ),
        NativeCall::CommitRamdisk => (
            None,
            recovery.loads[0].command.clone(),
            recovery.command_timeout_seconds * 1_000,
        ),
        NativeCall::SendDevicetree => (
            Some((&materialization.inputs.devicetree_img3).into()),
            None,
            recovery.loads[1].send_timeout_seconds * 1_000,
        ),
        NativeCall::CommitDevicetree => (
            None,
            recovery.loads[1].command.clone(),
            recovery.command_timeout_seconds * 1_000,
        ),
        NativeCall::SendKernelcache => (
            Some((&materialization.inputs.kernelcache_img3).into()),
            None,
            recovery.loads[2].send_timeout_seconds * 1_000,
        ),
        NativeCall::DrainConsole => (None, None, recovery.console_drain.timeout_milliseconds),
        NativeCall::Bootx => (
            None,
            Some(recovery.bootx.command.clone()),
            recovery.command_timeout_seconds * 1_000,
        ),
    };
    Ok(CallIntent {
        launch_contract_sha256: contract.sha256().into(),
        boot_payload_sha256: materialization.boot_payload_sha256.clone(),
        call,
        call_budget: 1,
        member,
        command,
        timeout_milliseconds,
    })
}

fn route_intent(
    contract: &LaunchContract,
    route: &NativeRouteBinding,
    call: NativeCall,
) -> CallIntent {
    let recovery = &contract.description().recovery;
    let (member, command, timeout_milliseconds) = match call {
        NativeCall::SetBlue => (
            None,
            Some(recovery.preflight.color_command.clone()),
            recovery.command_timeout_seconds * 1_000,
        ),
        NativeCall::SendRamdisk => (
            Some(route.inputs.ramdisk.clone()),
            None,
            recovery.loads[0].send_timeout_seconds * 1_000,
        ),
        NativeCall::CommitRamdisk => (
            None,
            recovery.loads[0].command.clone(),
            recovery.command_timeout_seconds * 1_000,
        ),
        NativeCall::SendDevicetree => (
            Some(route.inputs.devicetree_img3.clone()),
            None,
            recovery.loads[1].send_timeout_seconds * 1_000,
        ),
        NativeCall::CommitDevicetree => (
            None,
            recovery.loads[1].command.clone(),
            recovery.command_timeout_seconds * 1_000,
        ),
        NativeCall::SendKernelcache => (
            Some(route.inputs.kernelcache_img3.clone()),
            None,
            recovery.loads[2].send_timeout_seconds * 1_000,
        ),
        NativeCall::DrainConsole => (None, None, recovery.console_drain.timeout_milliseconds),
        NativeCall::Bootx => (
            None,
            Some(recovery.bootx.command.clone()),
            recovery.command_timeout_seconds * 1_000,
        ),
    };
    CallIntent {
        launch_contract_sha256: contract.sha256().into(),
        boot_payload_sha256: route.boot_payload_sha256.clone(),
        call,
        call_budget: 1,
        member,
        command,
        timeout_milliseconds,
    }
}

fn gate<L: Ledger>(ledger: &mut L, expected: &CallIntent, phase: Phase) -> Result<Gate> {
    let state = match ledger.state(expected.call) {
        Ok(state) => state,
        Err(_) => {
            return Ok(Gate::Inspection(inspection(
                Phase::Ledger,
                "the native call ledger needs inspection",
            )))
        }
    };
    match state {
        CallState::Fresh => {
            if ledger.begin(expected).is_err() {
                return Ok(Gate::Inspection(inspection(
                    Phase::Ledger,
                    "the native call intent needs inspection",
                )));
            }
            Ok(Gate::Invoke)
        }
        CallState::Intent(found) => {
            if found != *expected {
                return Err(Error::new(
                    Code::Format,
                    "a native call intent differs from this launch",
                ));
            }
            Ok(Gate::Inspection(inspection(
                phase,
                "a prior native call has an uncertain outcome",
            )))
        }
        CallState::Complete(receipt) => {
            validate_receipt(&receipt, expected)?;
            Ok(Gate::Done(receipt))
        }
    }
}

fn audit_ledger<L: Ledger>(
    contract: &LaunchContract,
    materialization: &Materialization,
    ledger: &mut L,
) -> Result<LedgerAudit> {
    enum Frontier {
        CompletedPrefix,
        Intent,
        Fresh,
    }

    let mut frontier = Frontier::CompletedPrefix;
    let mut latest_completed_send = None;
    for call in CALLS {
        let expected = intent(contract, materialization, call)?;
        let state = match ledger.state(call) {
            Ok(state) => state,
            Err(_) => {
                return Ok(LedgerAudit::Inspection(inspection(
                    Phase::Ledger,
                    "the native call ledger needs inspection",
                )))
            }
        };
        match (&frontier, state) {
            (Frontier::CompletedPrefix, CallState::Complete(receipt)) => {
                validate_receipt(&receipt, &expected)?;
                if matches!(
                    call,
                    NativeCall::SendRamdisk
                        | NativeCall::SendDevicetree
                        | NativeCall::SendKernelcache
                ) {
                    latest_completed_send = Some(call);
                }
            }
            (Frontier::CompletedPrefix, CallState::Intent(found)) => {
                if found != expected {
                    return Err(Error::new(
                        Code::Format,
                        "a native call intent differs from this launch",
                    ));
                }
                frontier = Frontier::Intent;
            }
            (Frontier::CompletedPrefix, CallState::Fresh) => frontier = Frontier::Fresh,
            (Frontier::Intent | Frontier::Fresh, CallState::Fresh) => {}
            (Frontier::Intent | Frontier::Fresh, _) => {
                return Err(Error::new(
                    Code::Format,
                    "the native call ledger is not a canonical completed prefix",
                ))
            }
        }
    }
    Ok(LedgerAudit::Ready {
        latest_completed_send,
    })
}

fn validate_receipt(receipt: &CallReceipt, expected: &CallIntent) -> Result<()> {
    let outcome_ok = match expected.call {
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
    let time_ok = if expected.call == NativeCall::Bootx {
        receipt.dispatched_at_unix.is_some()
    } else {
        receipt.dispatched_at_unix.is_none()
    };
    if receipt.intent != *expected || !outcome_ok || !time_ok {
        return Err(Error::new(
            Code::Format,
            "a native call completion receipt differs from this launch",
        ));
    }
    Ok(())
}

fn completed(
    intent: CallIntent,
    outcome: CallOutcome,
    dispatched_at_unix: Option<i64>,
) -> CallReceipt {
    CallReceipt {
        intent,
        outcome,
        dispatched_at_unix,
    }
}

fn run_command<L, R>(
    ledger: &mut L,
    recovery: &mut R,
    call_intent: CallIntent,
    phase: Phase,
    failure: &'static str,
) -> Result<Option<Progress>>
where
    L: Ledger,
    R: RecoveryTransport,
{
    match gate(ledger, &call_intent, phase)? {
        Gate::Invoke => {
            let command = call_intent.command.as_deref().ok_or_else(|| {
                Error::new(Code::Format, "a native command intent has no command")
            })?;
            let timeout = Duration::from_millis(call_intent.timeout_milliseconds);
            let outcome = recovery.command(command, timeout);
            let receipt_outcome = match outcome {
                Ok(CommandOutcome::Acknowledged) => CallOutcome::Acknowledged,
                _ => return Ok(Some(inspection(phase, failure))),
            };
            let receipt = completed(call_intent, receipt_outcome, None);
            if ledger.finish(&receipt).is_err() {
                return Ok(Some(inspection(
                    Phase::Ledger,
                    "the native command completion receipt needs inspection",
                )));
            }
            Ok(None)
        }
        Gate::Done(_) => Ok(None),
        Gate::Inspection(progress) => Ok(Some(progress)),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_load<L, R>(
    contract: &LaunchContract,
    materialization: &Materialization,
    ledger: &mut L,
    recovery: &mut R,
    send_call: NativeCall,
    command_call: Option<NativeCall>,
    member: &Member,
    load_index: usize,
    send_phase: Phase,
    command_phase: Phase,
    verify_completed_send: bool,
) -> Result<Option<Progress>>
where
    L: Ledger,
    R: RecoveryTransport,
{
    let send_intent = intent(contract, materialization, send_call)?;
    let send_was_complete = match ledger.state(send_call) {
        Ok(CallState::Fresh) => false,
        Ok(CallState::Intent(found)) => {
            if found != send_intent {
                return Err(Error::new(
                    Code::Format,
                    "a native call intent differs from this launch",
                ));
            }
            return Ok(Some(inspection(
                send_phase,
                "a prior native call has an uncertain outcome",
            )));
        }
        Ok(CallState::Complete(receipt)) => {
            validate_receipt(&receipt, &send_intent)?;
            true
        }
        Err(_) => {
            return Ok(Some(inspection(
                Phase::Ledger,
                "the native call ledger needs inspection",
            )))
        }
    };

    if send_was_complete && !verify_completed_send {
        let Some(call) = command_call else {
            return Err(Error::new(
                Code::Format,
                "the native load resume frontier is invalid",
            ));
        };
        let command_intent = intent(contract, materialization, call)?;
        return match ledger.state(call) {
            Ok(CallState::Complete(receipt)) => {
                validate_receipt(&receipt, &command_intent)?;
                Ok(None)
            }
            Ok(CallState::Fresh | CallState::Intent(_)) => Err(Error::new(
                Code::Format,
                "the native load resume frontier is invalid",
            )),
            Err(_) => Ok(Some(inspection(
                Phase::Ledger,
                "the native call ledger needs inspection",
            ))),
        };
    }

    require_getenv(
        recovery,
        contract,
        "loadaddr",
        &contract.description().recovery.preflight.loadaddr,
        send_phase,
    )?;

    if !send_was_complete {
        if let Some(call) = command_call {
            match ledger.state(call) {
                Ok(CallState::Fresh) => {}
                Ok(CallState::Intent(_) | CallState::Complete(_)) => {
                    return Err(Error::new(
                        Code::Format,
                        "the native load call order changed during dispatch",
                    ))
                }
                Err(_) => {
                    return Ok(Some(inspection(
                        Phase::Ledger,
                        "the native call ledger needs inspection",
                    )))
                }
            }
        }
        let payload = read_member(materialization, member, send_phase)?;
        match gate(ledger, &send_intent, send_phase)? {
            Gate::Invoke => {
                if recovery
                    .send(
                        &payload,
                        Duration::from_millis(send_intent.timeout_milliseconds),
                    )
                    .is_err()
                {
                    return Ok(Some(inspection(
                        send_phase,
                        "the recovery payload transfer needs inspection",
                    )));
                }
                let receipt = completed(send_intent, CallOutcome::Transferred, None);
                if ledger.finish(&receipt).is_err() {
                    return Ok(Some(inspection(
                        Phase::Ledger,
                        "the payload completion receipt needs inspection",
                    )));
                }
            }
            Gate::Done(_) => {}
            Gate::Inspection(progress) => return Ok(Some(progress)),
        }
    }

    let load = &contract.description().recovery.loads[load_index];
    require_getenv(recovery, contract, "filesize", &load.filesize, send_phase)?;
    if let Some(call) = command_call {
        let command_intent = intent(contract, materialization, call)?;
        if let Some(progress) = run_command(
            ledger,
            recovery,
            command_intent,
            command_phase,
            "the recovery load command needs inspection",
        )? {
            return Ok(Some(progress));
        }
    }
    Ok(None)
}

fn require_getenv<R: RecoveryTransport>(
    recovery: &mut R,
    contract: &LaunchContract,
    name: &str,
    expected: &str,
    phase: Phase,
) -> Result<()> {
    let value = recovery.getenv(
        name,
        Duration::from_secs(contract.description().recovery.getenv_timeout_seconds),
    );
    match value {
        Ok(value) if value == expected => Ok(()),
        _ => Err(Error::new(
            Code::DeviceChanged,
            match phase {
                Phase::RecoveryPreflight => "the recovery preflight value differs",
                Phase::Bootx => "the final recovery load address differs",
                _ => "the recovery load value differs",
            },
        )),
    }
}

fn collect_receipts<L: Ledger>(
    contract: &LaunchContract,
    materialization: &Materialization,
    ledger: &mut L,
) -> Result<Vec<CallReceipt>> {
    let mut receipts = Vec::with_capacity(CALLS.len());
    for call in CALLS {
        let expected = intent(contract, materialization, call)?;
        match ledger.state(call)? {
            CallState::Complete(receipt) => {
                validate_receipt(&receipt, &expected)?;
                receipts.push(receipt);
            }
            _ => {
                return Err(Error::new(
                    Code::Format,
                    "the native call receipt set is incomplete",
                ))
            }
        }
    }
    Ok(receipts)
}

fn validate_native_proof(
    proof: &NativeSshProof,
    contract: &LaunchContract,
    materialization: &Materialization,
    bootx_at: i64,
    observed_at: i64,
    keyed_endpoint_at: i64,
) -> Result<()> {
    let deadline = native_deadline(contract, bootx_at)?;
    if proof.marker_sha256 != materialization.inputs.recovery_marker.sha256
        || proof.host_key_sha256 != materialization.host_key.sha256
        || proof.mounts != contract.description().native_endpoint.mounts
        || observed_at < bootx_at
        || keyed_endpoint_at < observed_at
        || keyed_endpoint_at > deadline
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "the keyed native identity proof differs from this launch",
        ));
    }
    Ok(())
}

fn validate_native_observation_window(
    contract: &LaunchContract,
    bootx_at: i64,
    observed_at: i64,
) -> Result<()> {
    let deadline = native_deadline(contract, bootx_at)?;
    if observed_at < bootx_at || observed_at > deadline {
        return Err(Error::new(
            Code::DeviceChanged,
            "the native endpoint appeared outside the provider time window",
        ));
    }
    Ok(())
}

fn native_deadline(contract: &LaunchContract, bootx_at: i64) -> Result<i64> {
    let window = i64::try_from(
        contract
            .description()
            .native_endpoint
            .bootx_to_keyed_endpoint_seconds_maximum,
    )
    .map_err(|_| Error::new(Code::Format, "the native endpoint window is invalid"))?;
    bootx_at
        .checked_add(window)
        .ok_or_else(|| Error::new(Code::Format, "the native endpoint window is invalid"))
}

fn read_member(
    materialization: &Materialization,
    member: &Member,
    phase: Phase,
) -> Result<Vec<u8>> {
    read_member_inner(materialization, member, phase, |_| {})
}

pub(crate) fn read_entry_member(
    materialization: &Materialization,
    member: &Member,
) -> Result<Vec<u8>> {
    read_member_inner(materialization, member, Phase::EntryProof, |_| {})
}

fn read_member_inner<F>(
    materialization: &Materialization,
    member: &Member,
    _phase: Phase,
    before_named_check: F,
) -> Result<Vec<u8>>
where
    F: FnOnce(&std::path::Path),
{
    if member.path.is_empty()
        || member.path.starts_with('/')
        || member
            .path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !sha256_text(&member.sha256)
    {
        return Err(Error::new(
            Code::Format,
            "a native material member has invalid metadata",
        ));
    }
    let path = materialization.root.join(&member.path);
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| Error::new(Code::Io, "a native material member cannot be reopened"))?;
    let metadata = file
        .metadata()
        .map_err(|_| Error::new(Code::Io, "a native material member cannot be inspected"))?;
    if !metadata.file_type().is_file()
        || metadata.len() != member.bytes
        || metadata.mode() & 0o7777 != member.mode
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
    {
        return Err(Error::new(
            Code::Format,
            "a native material member changed before dispatch",
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(member.bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Error::new(Code::Io, "a native material member cannot be read"))?;
    if bytes.len() as u64 != member.bytes || sha256(&bytes) != member.sha256 {
        return Err(Error::new(
            Code::Format,
            "a native material member changed before dispatch",
        ));
    }
    before_named_check(&path);
    let named = std::fs::symlink_metadata(&path).map_err(|_| {
        Error::new(
            Code::Io,
            "a native material member name cannot be rechecked",
        )
    })?;
    if !named.file_type().is_file()
        || named.file_type().is_symlink()
        || named.len() != member.bytes
        || named.mode() & 0o7777 != member.mode
        || named.uid() != unsafe { libc::geteuid() }
        || named.nlink() != 1
        || named.dev() != metadata.dev()
        || named.ino() != metadata.ino()
    {
        return Err(Error::new(
            Code::Format,
            "a native material member name changed during dispatch",
        ));
    }
    Ok(bytes)
}

fn boot_receipt_digest(receipt: &BootReceipt) -> Result<String> {
    let mut value = serde_json::to_value(receipt)
        .map_err(|_| Error::new(Code::Format, "the native boot receipt cannot be encoded"))?;
    value
        .as_object_mut()
        .expect("boot receipt is an object")
        .remove("receipt_sha256");
    let bytes = serde_json::to_vec(&canonical_value(value))
        .map_err(|_| Error::new(Code::Format, "the native boot receipt cannot be encoded"))?;
    Ok(sha256(&bytes))
}

fn encode_boot_receipt(receipt: &BootReceipt) -> Result<Vec<u8>> {
    if receipt.receipt_sha256 != boot_receipt_digest(receipt)? {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt digest is invalid",
        ));
    }
    serde_json::to_vec(&canonical_value(serde_json::to_value(receipt).map_err(
        |_| Error::new(Code::Format, "the native boot receipt cannot be encoded"),
    )?))
    .map_err(|_| Error::new(Code::Format, "the native boot receipt cannot be encoded"))
}

fn decode_boot_receipt(bytes: &[u8]) -> Result<BootReceipt> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| Error::new(Code::Format, "the native boot receipt is invalid JSON"))?;
    let canonical = serde_json::to_vec(&canonical_value(value.clone()))
        .map_err(|_| Error::new(Code::Format, "the native boot receipt cannot be encoded"))?;
    if canonical != bytes {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt is not canonical JSON",
        ));
    }
    let receipt: BootReceipt = serde_json::from_value(value)
        .map_err(|_| Error::new(Code::Format, "the native boot receipt fields are invalid"))?;
    if receipt.receipt_sha256 != boot_receipt_digest(&receipt)? {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt digest is invalid",
        ));
    }
    Ok(receipt)
}

fn canonical_value(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical_value).collect()),
        Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical_value(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

fn validate_receipt_directory(directory: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(directory).map_err(|_| {
        Error::new(
            Code::Io,
            "the native boot receipt directory cannot be inspected",
        )
    })?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.mode() & 0o7777 != 0o700
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt directory is not owner-private",
        ));
    }
    Ok(())
}

fn read_boot_receipt(path: &Path) -> Result<Vec<u8>> {
    read_boot_receipt_inner(path, |_| {})
}

fn read_boot_receipt_inner<F>(path: &Path, before_named_check: F) -> Result<Vec<u8>>
where
    F: FnOnce(&Path),
{
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| Error::new(Code::Io, "the native boot receipt cannot be opened"))?;
    let metadata = file
        .metadata()
        .map_err(|_| Error::new(Code::Io, "the native boot receipt cannot be inspected"))?;
    if !metadata.file_type().is_file()
        || metadata.mode() & 0o7777 != 0o600
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.len() == 0
        || metadata.len() > MAX_BOOT_RECEIPT_BYTES
    {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt file is unsafe",
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_BOOT_RECEIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::new(Code::Io, "the native boot receipt cannot be read"))?;
    if bytes.len() as u64 != metadata.len() {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt changed while it was read",
        ));
    }
    before_named_check(path);
    let named = fs::symlink_metadata(path)
        .map_err(|_| Error::new(Code::Io, "the native boot receipt name cannot be rechecked"))?;
    if !named.file_type().is_file()
        || named.file_type().is_symlink()
        || named.mode() & 0o7777 != 0o600
        || named.uid() != unsafe { libc::geteuid() }
        || named.nlink() != 1
        || named.len() != metadata.len()
        || named.dev() != metadata.dev()
        || named.ino() != metadata.ino()
    {
        return Err(Error::new(
            Code::Format,
            "the native boot receipt name changed while it was read",
        ));
    }
    Ok(bytes)
}

fn persist_new_boot_receipt(
    directory: &Path,
    destination: &Path,
    receipt: &BootReceipt,
) -> Result<()> {
    let bytes = encode_boot_receipt(receipt)?;
    if bytes.len() as u64 > MAX_BOOT_RECEIPT_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the native boot receipt exceeds its size limit",
        ));
    }
    let sequence = BOOT_RECEIPT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = directory.join(format!(
        ".native-boot-receipt.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&temporary)
            .map_err(|_| Error::new(Code::Io, "the native boot receipt cannot be staged"))?;
        file.write_all(&bytes)
            .map_err(|_| Error::new(Code::Io, "the native boot receipt cannot be written"))?;
        file.sync_all()
            .map_err(|_| Error::new(Code::Io, "the native boot receipt cannot be synced"))?;
        match fs::hard_link(&temporary, destination) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => {
                return Err(Error::new(
                    Code::Io,
                    "the native boot receipt cannot be published",
                ))
            }
        }
        fs::remove_file(&temporary).map_err(|_| {
            Error::new(
                Code::Io,
                "the native boot receipt staging file cannot be removed",
            )
        })?;
        sync_receipt_directory(directory)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn sync_receipt_directory(directory: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(directory)
        .map_err(|_| {
            Error::new(
                Code::Io,
                "the native boot receipt directory cannot be opened",
            )
        })?;
    file.sync_all().map_err(|_| {
        Error::new(
            Code::Io,
            "the native boot receipt directory cannot be synced",
        )
    })
}

fn inspection(phase: Phase, reason: &'static str) -> Progress {
    Progress::InspectionRequired { phase, reason }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sha256_text(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::entry::{
        self, EntryAction, NativeRecoveryObservation, NativeSessionEvidence, Store as EntryStore,
    };
    use crate::external_resize::journal::{
        linux_boot_payload_sha256, CompletedRunReceipt, ContentReceipt, LinuxRouteBinding,
        NativeInputsBinding, NativeMaterializationBinding, NativePublicKeyBinding, Operation,
        ProviderBinding, ReleaseBinding, RouteBinding, RunBinding,
    };
    use crate::external_resize::native_materialization::Inputs;
    use crate::external_resize::native_dispatch_ledger::Store as DurableLedger;
    use crate::external_resize::run_discovery::{self, RunDisposition, RunPurpose};
    use orchard_boards::release::Receipt;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::rc::Rc;

    const PRIVATE_SENTINEL: &str = "PRIVATE-DIAGNOSTIC-SENTINEL";

    struct Fixture {
        _temporary: tempfile::TempDir,
        provider: Provider,
        materialization: Materialization,
        route: NativeRouteBinding,
        target: TargetIdentity,
        handoff: HandoffReceipt,
    }

    fn member(root: &Path, path: &str, mode: u32, bytes: &[u8]) -> Member {
        let destination = root.join(path);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::write(&destination, bytes).unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(mode)).unwrap();
        Member {
            path: path.into(),
            bytes: bytes.len() as u64,
            mode,
            sha256: sha256(bytes),
        }
    }

    fn receipt(name: &str) -> Receipt {
        Receipt {
            url: format!("file:///{name}"),
            bytes: 1,
            sha256: "a".repeat(64),
            expanded_bytes: None,
        }
    }

    fn journal_content(name: &str, digest: &str) -> ContentReceipt {
        ContentReceipt {
            url: format!("https://example.invalid/{name}"),
            bytes: 4096,
            sha256: digest.into(),
        }
    }

    fn journal_member(path: &str, mode: u32, digest: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1024,
            mode,
            sha256: digest.into(),
        }
    }

    fn run_binding(fixture: &Fixture) -> RunBinding {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let c = "c".repeat(64);
        let d = "d".repeat(64);
        let mut binding = RunBinding {
            run_id: "01234567-89ab-cdef-8123-456789abcdef".into(),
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
                index_sha256: a.clone(),
                archive_sha256: b.clone(),
                manifest_sha256: c.clone(),
                source_revision: "a".repeat(40),
                driver_revision: "b".repeat(40),
                orchard_recovery_revision: "c".repeat(40),
                storage_fence_sha256: d.clone(),
            },
            routes: RouteBinding {
                native: fixture.route.clone(),
                linux: LinuxRouteBinding {
                    name: "p105-resize-linux".into(),
                    orchard_repository: "OrchardLinux/orchard".into(),
                    orchard_revision: "c".repeat(40),
                    index: journal_content("index.toml", &a),
                    release: journal_content("release.toml", &b),
                    platform_layer: journal_content("platform.tar.gz", &c),
                    install_tools: journal_content("install-tools.tar.gz", &d),
                    m1n1: journal_content("m1n1-armv7.macho", &a),
                    m1n1_revision: "e".repeat(40),
                    m1n1_source_key: b.clone(),
                    devicetree: journal_member("boot/p105.dtb", 0o644, &c),
                    storage_fence: journal_member("install/storage-fence", 0o755, &d),
                    authorized_keys: journal_member("install/authorized_keys", 0o600, &a),
                    authorized_key_blob_sha256: fixture
                        .route
                        .materialization
                        .client_public
                        .blob_sha256
                        .clone(),
                    boot_payload_sha256: String::new(),
                },
            },
        };
        binding.routes.linux.boot_payload_sha256 = linux_boot_payload_sha256(&binding).unwrap();
        binding
    }

    fn qualify_entry_members(fixture: &mut Fixture) {
        fixture.provider.launch = crate::external_resize::native_provider::test_launch_contract();
        fixture.materialization.inputs.ios_kloader = Member {
            path: "inputs/kloader".into(),
            bytes: 52_064,
            mode: 0o755,
            sha256: "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132".into(),
        };
        fixture.materialization.inputs.ibec_raw = Member {
            path: "inputs/iBEC.raw".into(),
            bytes: 282_624,
            mode: 0o644,
            sha256: "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9".into(),
        };
        fixture.materialization.host_key.bytes = 106;
        fixture.materialization.host_public_sha256 =
            fixture.materialization.host_key.sha256.clone();
        fixture.route.launch_contract_sha256 = fixture.provider.launch.sha256().into();
        fixture.route.host_key = (&fixture.materialization.host_key).into();
        fixture.route.materialization.host_public.bytes = 106;
        fixture.route.materialization.host_public.sha256 =
            fixture.materialization.host_public_sha256.clone();
        fixture.route.inputs.ios_kloader = (&fixture.materialization.inputs.ios_kloader).into();
        fixture.route.inputs.ibec_raw = (&fixture.materialization.inputs.ibec_raw).into();
        let target = TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0x1f5e41c7da8".into(),
            capacity_bytes: 64_000_000_000,
        };
        fixture.route.boot_payload_sha256 =
            native_route_boot_payload_sha256(&target, &fixture.route).unwrap();
        fixture.materialization.boot_payload_sha256 = fixture.route.boot_payload_sha256.clone();
    }

    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temporary.path().join("materialized");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let host_key = member(
            &root,
            "etc/ssh/ssh_host_ed25519_key.pub",
            0o644,
            b"ssh-ed25519 host\n",
        );
        let inputs = Inputs {
            ios_kloader: member(&root, "inputs/kloader", 0o755, b"kloader"),
            ibss_raw: member(&root, "inputs/iBSS.raw", 0o644, b"ibss"),
            ibec_raw: member(&root, "inputs/iBEC.raw", 0o644, b"ibec"),
            ramdisk: member(&root, "inputs/ramdisk.dmg", 0o600, b"ramdisk"),
            devicetree_img3: member(&root, "inputs/devicetree.img3", 0o644, b"devicetree"),
            kernelcache_img3: member(&root, "inputs/kernelcache.img3", 0o644, b"kernelcache"),
            recovery_marker: member(&root, "inputs/recovery-marker", 0o644, b"recovery-marker"),
        };
        let mut materialization = Materialization {
            root,
            provider_index: receipt("index"),
            provider_archive: receipt("archive"),
            manifest_sha256: "0".repeat(64),
            request_sha256: "d".repeat(64),
            client_public_sha256: "e".repeat(64),
            client_blob_sha256: "f".repeat(64),
            host_public_sha256: host_key.sha256.clone(),
            host_public_blob_sha256: "1".repeat(64),
            host_key,
            inputs,
            boot_payload_sha256: "b".repeat(64),
        };
        let contract = crate::external_resize::native_provider::test_launch_contract_for_members(
            &materialization.inputs.ios_kloader,
            &materialization.inputs.ibec_raw,
        );
        let provider = Provider {
            root: temporary.path().join("provider"),
            route: "p105-resize-native".into(),
            platform: "darwin-arm64".into(),
            index: materialization.provider_index.clone(),
            archive: materialization.provider_archive.clone(),
            manifest_sha256: "c".repeat(64),
            source_repository: "example/native-provider".into(),
            source_revision: "d".repeat(40),
            materializer: Member {
                path: "bin/materialize-native".into(),
                bytes: 1,
                mode: 0o755,
                sha256: "7".repeat(64),
            },
            launcher: Member {
                path: "bin/launch-native".into(),
                bytes: 1,
                mode: 0o755,
                sha256: "9".repeat(64),
            },
            launch: contract,
            recipe: Member {
                path: "recipe/p105-13G36.json".into(),
                bytes: 1,
                mode: 0o644,
                sha256: "8".repeat(64),
            },
        };
        let target = TargetIdentity {
            ecid: "000001f5e41c7da8".into(),
            location: "0x2110000".into(),
            serial_number: "F4KJQ5SNF195".into(),
        };
        let content = |receipt: &Receipt| ContentReceipt {
            url: receipt.url.clone(),
            bytes: receipt.bytes,
            sha256: receipt.sha256.clone(),
        };
        let target_binding = TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0x1f5e41c7da8".into(),
            capacity_bytes: 64_000_000_000,
        };
        let mut route = NativeRouteBinding {
            name: "p105-resize-native".into(),
            provider: ProviderBinding {
                repository: provider.source_repository.clone(),
                revision: provider.source_revision.clone(),
                index: content(&materialization.provider_index),
                archive: content(&materialization.provider_archive),
                manifest_sha256: provider.manifest_sha256.clone(),
                materializer: (&provider.materializer).into(),
                recipe: (&provider.recipe).into(),
            },
            launch_contract_sha256: provider.launch.sha256().into(),
            materialization: NativeMaterializationBinding {
                request: MemberReceipt {
                    path: "native/materialize-request.json".into(),
                    bytes: 1,
                    mode: 0o600,
                    sha256: materialization.request_sha256.clone(),
                },
                manifest: MemberReceipt {
                    path: "native/materialized/MANIFEST.json".into(),
                    bytes: 1,
                    mode: 0o600,
                    sha256: materialization.manifest_sha256.clone(),
                },
                client_public: NativePublicKeyBinding {
                    algorithm: "ssh-ed25519".into(),
                    bytes: 108,
                    sha256: materialization.client_public_sha256.clone(),
                    blob_sha256: materialization.client_blob_sha256.clone(),
                    comment: "orchard-p105-client-012345".into(),
                },
                host_public: NativePublicKeyBinding {
                    algorithm: "ssh-ed25519".into(),
                    bytes: materialization.host_key.bytes,
                    sha256: materialization.host_public_sha256.clone(),
                    blob_sha256: materialization.host_public_blob_sha256.clone(),
                    comment: "orchard-p105-host-012345".into(),
                },
            },
            launcher: (&provider.launcher).into(),
            host_key: (&materialization.host_key).into(),
            inputs: NativeInputsBinding {
                ios_kloader: (&materialization.inputs.ios_kloader).into(),
                ibss_raw: (&materialization.inputs.ibss_raw).into(),
                ibec_raw: (&materialization.inputs.ibec_raw).into(),
                ramdisk: (&materialization.inputs.ramdisk).into(),
                devicetree_img3: (&materialization.inputs.devicetree_img3).into(),
                kernelcache_img3: (&materialization.inputs.kernelcache_img3).into(),
                recovery_marker: (&materialization.inputs.recovery_marker).into(),
            },
            boot_payload_sha256: String::new(),
        };
        route.boot_payload_sha256 =
            native_route_boot_payload_sha256(&target_binding, &route).unwrap();
        materialization.boot_payload_sha256 = route.boot_payload_sha256.clone();
        let handoff = HandoffReceipt::test_receipt(
            provider.launch.sha256().into(),
            materialization.boot_payload_sha256.clone(),
            "2".repeat(64),
            "3".repeat(64),
            "4".repeat(64),
            "5".repeat(64),
            "6".repeat(64),
            (&materialization.inputs.ios_kloader).into(),
            (&materialization.inputs.ibec_raw).into(),
            "native-recovery-ibec",
            1,
            super::super::entry::NativeRecoveryObservation {
                mode: "recovery".into(),
                product: "Apple Mobile Device (Recovery Mode)".into(),
                ecid: target.ecid.clone(),
                location: target.location.clone(),
                chip_id: "8942".into(),
                board_id: "0a".into(),
                serial_number: target.serial_number.clone(),
                transition_submitted_at_unix: 1_800_000_000,
                observation_started_at_unix: 1_800_000_010,
                recovery_observed_at_unix: 1_800_000_019,
                observation_timeout_seconds: 30,
            },
        );
        Fixture {
            _temporary: temporary,
            provider,
            materialization,
            route,
            target,
            handoff,
        }
    }

    fn replace_handoff(
        fixture: &mut Fixture,
        transition_evidence_sha256: String,
        recovery: super::super::entry::NativeRecoveryObservation,
    ) {
        fixture.handoff = HandoffReceipt::test_receipt(
            fixture.handoff.launch_contract_sha256().into(),
            fixture.handoff.boot_payload_sha256().into(),
            fixture.handoff.entry_ledger_binding_sha256().into(),
            fixture.handoff.entry_ledger_receipt_sha256().into(),
            fixture.handoff.transition_request_sha256().into(),
            transition_evidence_sha256,
            fixture.handoff.handoff_sha256().into(),
            fixture.handoff.kloader().clone(),
            fixture.handoff.payload().clone(),
            "native-recovery-ibec",
            fixture.handoff.transition_calls(),
            recovery,
        );
    }

    #[derive(Default)]
    struct MemoryLedger {
        states: BTreeMap<NativeCall, CallState>,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Ledger for MemoryLedger {
        fn state(&mut self, call: NativeCall) -> Result<CallState> {
            Ok(self.states.get(&call).cloned().unwrap_or(CallState::Fresh))
        }

        fn begin(&mut self, intent: &CallIntent) -> Result<()> {
            if !matches!(self.states.get(&intent.call), None | Some(CallState::Fresh)) {
                return Err(Error::new(Code::Refused, "duplicate begin"));
            }
            self.events
                .borrow_mut()
                .push(format!("begin:{:?}", intent.call));
            self.states
                .insert(intent.call, CallState::Intent(intent.clone()));
            Ok(())
        }

        fn finish(&mut self, receipt: &CallReceipt) -> Result<()> {
            if self.states.get(&receipt.intent.call)
                != Some(&CallState::Intent(receipt.intent.clone()))
            {
                return Err(Error::new(Code::Refused, "finish without intent"));
            }
            self.events
                .borrow_mut()
                .push(format!("finish:{:?}", receipt.intent.call));
            self.states
                .insert(receipt.intent.call, CallState::Complete(receipt.clone()));
            Ok(())
        }
    }

    struct FakeRecovery {
        events: Rc<RefCell<Vec<String>>>,
        sends: usize,
        filesize_override: Option<String>,
        fail_command: Option<String>,
        uncertain_bootx: bool,
    }

    impl RecoveryTransport for FakeRecovery {
        fn getenv(&mut self, name: &str, timeout: Duration) -> Result<String> {
            assert_eq!(timeout, Duration::from_secs(30));
            self.events.borrow_mut().push(format!("getenv:{name}"));
            match name {
                "loadaddr" => Ok("0x80000000".into()),
                "ramdisk-size" => Ok("0x4000000".into()),
                "filesize" => Ok(if let Some(value) = &self.filesize_override {
                    value.clone()
                } else {
                    match self.sends {
                        1 => "0x200005c",
                        2 => "0x13870",
                        3 => "0xa3badc",
                        _ => return Err(Error::new(Code::Usb, PRIVATE_SENTINEL)),
                    }
                    .into()
                }),
                _ => Err(Error::new(Code::Usb, PRIVATE_SENTINEL)),
            }
        }

        fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
            assert_eq!(timeout, Duration::from_secs(180));
            self.sends += 1;
            let expected = match self.sends {
                1 => b"ramdisk".as_slice(),
                2 => b"devicetree".as_slice(),
                3 => b"kernelcache".as_slice(),
                _ => panic!("unexpected recovery send"),
            };
            assert_eq!(payload, expected);
            self.events
                .borrow_mut()
                .push(format!("send-recovery:{}", self.sends));
            Ok(())
        }

        fn command(&mut self, command: &str, timeout: Duration) -> Result<CommandOutcome> {
            assert_eq!(timeout, Duration::from_secs(30));
            self.events.borrow_mut().push(format!("command:{command}"));
            if self.fail_command.as_deref() == Some(command) {
                return Err(Error::new(Code::Usb, PRIVATE_SENTINEL));
            }
            if command == "bootx" && self.uncertain_bootx {
                return Err(Error::new(Code::Usb, PRIVATE_SENTINEL));
            }
            Ok(CommandOutcome::Acknowledged)
        }

        fn drain_console(
            &mut self,
            contract: &super::super::native_provider::ConsoleDrain,
        ) -> Result<ConsoleDrainResult> {
            assert_eq!(contract.interface, 1);
            assert_eq!(contract.input_alt, 1);
            assert_eq!(contract.output_alt, 0);
            assert_eq!(contract.bulk_in_endpoint, 0x81);
            assert_eq!(contract.bytes_maximum, 4096);
            assert_eq!(contract.timeout_milliseconds, 250);
            self.events.borrow_mut().push("drain-console".into());
            Ok(ConsoleDrainResult {
                data: Vec::new(),
                bulk: BulkOutcome::TimedOut,
                interface_in_ok: true,
                interface_out_ok: true,
                release_ok: true,
            })
        }
    }

    struct FakeNative {
        events: Rc<RefCell<Vec<String>>>,
        times: Vec<i64>,
        observed: UsbIdentity,
        proof: NativeSshProof,
    }

    impl NativeTransport for FakeNative {
        fn unix_time(&mut self) -> Result<i64> {
            if self.times.is_empty() {
                return Err(Error::new(Code::Io, PRIVATE_SENTINEL));
            }
            Ok(self.times.remove(0))
        }

        fn observe_endpoint(&mut self, timeout: Duration) -> Result<Option<UsbIdentity>> {
            assert_eq!(timeout, Duration::from_secs(30));
            self.events.borrow_mut().push("observe-native".into());
            Ok(Some(self.observed.clone()))
        }

        fn keyed_ssh_proof(
            &mut self,
            endpoint: &NativeEndpointIdentity,
            host_public_key: &[u8],
            expected_marker: &[u8],
            timeout: Duration,
        ) -> Result<NativeSshProof> {
            assert_eq!(endpoint.port, 22);
            assert_eq!(host_public_key, b"ssh-ed25519 host\n");
            assert_eq!(expected_marker, b"recovery-marker");
            assert_eq!(timeout, Duration::from_secs(30));
            assert_eq!(
                self.events.borrow().last().map(String::as_str),
                Some("observe-native")
            );
            self.events.borrow_mut().push("keyed-ssh".into());
            Ok(self.proof.clone())
        }
    }

    fn transports(fixture: &Fixture) -> (Rc<RefCell<Vec<String>>>, FakeRecovery, FakeNative) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let endpoint = expected_endpoint(
            &fixture.target,
            &fixture.provider.launch.description().native_endpoint,
        );
        (
            events.clone(),
            FakeRecovery {
                events: events.clone(),
                sends: 0,
                filesize_override: None,
                fail_command: None,
                uncertain_bootx: false,
            },
            FakeNative {
                events,
                times: vec![1_000, 1_005, 1_006, 1_007, 1_008],
                observed: endpoint_usb_identity(&endpoint),
                proof: NativeSshProof {
                    marker_sha256: fixture
                        .materialization
                        .inputs
                        .recovery_marker
                        .sha256
                        .clone(),
                    host_key_sha256: fixture.materialization.host_key.sha256.clone(),
                    mounts: fixture
                        .provider
                        .launch
                        .description()
                        .native_endpoint
                        .mounts
                        .clone(),
                },
            },
        )
    }

    fn run(
        fixture: &Fixture,
        confirmations: Confirmations,
        ledger: &mut MemoryLedger,
        recovery: &mut FakeRecovery,
        native: &mut FakeNative,
    ) -> Result<Progress> {
        dispatch(
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
            confirmations,
            ledger,
            recovery,
            native,
        )
    }

    fn reach_blue(
        fixture: &Fixture,
        ledger: &mut MemoryLedger,
        recovery: &mut FakeRecovery,
        native: &mut FakeNative,
    ) {
        assert_eq!(
            run(fixture, Confirmations::default(), ledger, recovery, native,).unwrap(),
            Progress::HandoffRequired {
                handoff: Handoff::ConfirmBlueScreen
            }
        );
    }

    fn seed_complete(
        ledger: &mut MemoryLedger,
        fixture: &Fixture,
        call: NativeCall,
    ) -> CallReceipt {
        let call_intent = intent(&fixture.provider.launch, &fixture.materialization, call).unwrap();
        let outcome = match call {
            NativeCall::SendRamdisk | NativeCall::SendDevicetree | NativeCall::SendKernelcache => {
                CallOutcome::Transferred
            }
            NativeCall::SetBlue | NativeCall::CommitRamdisk | NativeCall::CommitDevicetree => {
                CallOutcome::Acknowledged
            }
            NativeCall::DrainConsole => CallOutcome::ConsoleEmpty,
            NativeCall::Bootx => CallOutcome::BootxAcknowledged,
        };
        let dispatched_at = (call == NativeCall::Bootx).then_some(1_000);
        let receipt = completed(call_intent, outcome, dispatched_at);
        ledger
            .states
            .insert(call, CallState::Complete(receipt.clone()));
        receipt
    }

    fn qualified_boot_receipt(fixture: &Fixture, handoff: &HandoffReceipt) -> BootReceipt {
        let calls = CALLS
            .into_iter()
            .map(|call| {
                let outcome = match call {
                    NativeCall::SendRamdisk
                    | NativeCall::SendDevicetree
                    | NativeCall::SendKernelcache => CallOutcome::Transferred,
                    NativeCall::SetBlue
                    | NativeCall::CommitRamdisk
                    | NativeCall::CommitDevicetree => CallOutcome::Acknowledged,
                    NativeCall::DrainConsole => CallOutcome::ConsoleEmpty,
                    NativeCall::Bootx => CallOutcome::BootxAcknowledged,
                };
                completed(
                    route_intent(&fixture.provider.launch, &fixture.route, call),
                    outcome,
                    (call == NativeCall::Bootx).then_some(1_000),
                )
            })
            .collect();
        let mut receipt = BootReceipt {
            kind: READY_KIND.into(),
            schema: 2,
            launch_contract_sha256: fixture.provider.launch.sha256().into(),
            boot_payload_sha256: fixture.route.boot_payload_sha256.clone(),
            entry: sealed_entry_proof(handoff),
            recovery: expected_recovery(&fixture.target, &fixture.provider.launch),
            endpoint: expected_endpoint(
                &fixture.target,
                &fixture.provider.launch.description().native_endpoint,
            ),
            host_key: fixture.route.host_key.clone(),
            marker: fixture.route.inputs.recovery_marker.clone(),
            bootx_at_unix: 1_000,
            native_observed_at_unix: 1_005,
            keyed_endpoint_at_unix: 1_006,
            mounts: fixture
                .provider
                .launch
                .description()
                .native_endpoint
                .mounts
                .clone(),
            calls,
            receipt_sha256: String::new(),
        };
        receipt.receipt_sha256 = boot_receipt_digest(&receipt).unwrap();
        receipt
    }

    fn terminal_ledger(fixture: &Fixture) -> MemoryLedger {
        let mut ledger = MemoryLedger::default();
        for call in CALLS {
            seed_complete(&mut ledger, fixture, call);
        }
        ledger
    }

    fn persist_qualified_boot_receipt(fixture: &Fixture, directory: &Path) -> BootReceipt {
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        let receipt = qualified_boot_receipt(fixture, &fixture.handoff);
        persist_boot_receipt(
            directory,
            &receipt,
            &fixture.provider,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
        )
        .unwrap();
        receipt
    }

    fn completed_load_number(prefix: usize) -> usize {
        CALLS[..prefix]
            .iter()
            .rev()
            .find_map(|call| match call {
                NativeCall::SendRamdisk => Some(1),
                NativeCall::SendDevicetree => Some(2),
                NativeCall::SendKernelcache => Some(3),
                _ => None,
            })
            .unwrap_or(0)
    }

    #[test]
    fn every_completed_prefix_resumes_from_its_live_recovery_frontier() {
        for prefix in 0..=CALLS.len() {
            let fixture = fixture();
            let (events, mut recovery, mut native) = transports(&fixture);
            recovery.sends = completed_load_number(prefix);
            let mut ledger = MemoryLedger {
                events: events.clone(),
                ..MemoryLedger::default()
            };
            for call in CALLS.into_iter().take(prefix) {
                seed_complete(&mut ledger, &fixture, call);
            }

            let progress = run(
                &fixture,
                Confirmations {
                    blue_screen_visible: true,
                },
                &mut ledger,
                &mut recovery,
                &mut native,
            )
            .unwrap();
            assert!(
                matches!(progress, Progress::Ready { .. }),
                "prefix {prefix}"
            );

            let events = events.borrow();
            for call in CALLS.into_iter().take(prefix) {
                assert!(
                    !events
                        .iter()
                        .any(|event| event == &format!("begin:{call:?}")),
                    "prefix {prefix} replayed {call:?}"
                );
            }
        }
    }

    #[test]
    fn completed_prefix_rejects_a_reset_recovery_load_state() {
        for prefix in 2..CALLS.len() {
            let fixture = fixture();
            let (events, mut recovery, mut native) = transports(&fixture);
            recovery.sends = completed_load_number(prefix);
            recovery.filesize_override = Some("0x1".into());
            let mut ledger = MemoryLedger {
                events: events.clone(),
                ..MemoryLedger::default()
            };
            for call in CALLS.into_iter().take(prefix) {
                seed_complete(&mut ledger, &fixture, call);
            }

            let error = run(
                &fixture,
                Confirmations {
                    blue_screen_visible: true,
                },
                &mut ledger,
                &mut recovery,
                &mut native,
            )
            .unwrap_err();
            assert_eq!(error.code, Code::DeviceChanged, "prefix {prefix}");
            assert!(
                !events
                    .borrow()
                    .iter()
                    .any(|event| event.starts_with("begin:")),
                "prefix {prefix} mutated its ledger after a recovery reset"
            );
        }
    }

    #[test]
    fn dispatches_exact_sequence_and_never_replays_completed_bootx() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        reach_blue(&fixture, &mut ledger, &mut recovery, &mut native);
        let progress = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        let Progress::Ready { endpoint, receipt } = progress else {
            panic!("dispatch did not finish")
        };
        assert_eq!(
            endpoint.udid,
            fixture.provider.launch.description().native_endpoint.udid
        );
        assert_eq!(receipt.calls.len(), CALLS.len());
        assert_eq!(receipt.entry.transition_calls, 1);
        assert!(sha256_text(receipt.sha256()));
        let receipt_directory = fixture
            .materialization
            .root
            .parent()
            .unwrap()
            .join("boot-receipt");
        fs::create_dir(&receipt_directory).unwrap();
        fs::set_permissions(&receipt_directory, fs::Permissions::from_mode(0o700)).unwrap();
        let persisted = persist_boot_receipt(
            &receipt_directory,
            &receipt,
            &fixture.provider,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
        )
        .unwrap();
        assert_eq!(persisted, *receipt);
        assert_eq!(
            open_boot_receipt(
                &receipt_directory,
                &fixture.provider,
                &fixture.route,
                &fixture.target,
                &fixture.handoff,
            )
            .unwrap(),
            *receipt
        );
        assert_eq!(
            persist_boot_receipt(
                &receipt_directory,
                &receipt,
                &fixture.provider,
                &fixture.route,
                &fixture.target,
                &fixture.handoff,
            )
            .unwrap(),
            *receipt
        );
        let receipt_path = receipt_directory.join(BOOT_RECEIPT_FILE);
        let hardlink = receipt_directory.join("receipt-hardlink");
        fs::hard_link(&receipt_path, &hardlink).unwrap();
        assert_eq!(
            open_boot_receipt(
                &receipt_directory,
                &fixture.provider,
                &fixture.route,
                &fixture.target,
                &fixture.handoff,
            )
            .unwrap_err()
            .code,
            Code::Format
        );
        fs::remove_file(hardlink).unwrap();

        let original = fs::read(&receipt_path).unwrap();
        let held = receipt_directory.join("held-receipt");
        let error = read_boot_receipt_inner(&receipt_path, |path| {
            fs::rename(path, &held).unwrap();
            fs::write(path, &original).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        })
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        fs::remove_file(&receipt_path).unwrap();
        fs::rename(held, &receipt_path).unwrap();

        let mut changed = fs::read(&receipt_path).unwrap();
        changed.push(b' ');
        fs::write(&receipt_path, changed).unwrap();
        assert_eq!(
            open_boot_receipt(
                &receipt_directory,
                &fixture.provider,
                &fixture.route,
                &fixture.target,
                &fixture.handoff,
            )
            .unwrap_err()
            .code,
            Code::Format
        );
        let first_events = events.borrow().clone();
        assert!(!first_events.iter().any(|event| event == "send-ibec"));
        assert_eq!(
            first_events
                .iter()
                .filter(|event| *event == "command:bootx")
                .count(),
            1
        );
        assert!(first_events
            .windows(2)
            .any(|window| window == ["observe-native", "keyed-ssh"]));

        let again = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        assert!(matches!(again, Progress::Ready { .. }));
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| *event == "command:bootx")
                .count(),
            1
        );
    }

    #[test]
    fn terminal_resume_uses_only_native_observation_and_keyed_proof() {
        let fixture = fixture();
        let receipt_directory = fixture
            .materialization
            .root
            .parent()
            .unwrap()
            .join("resume-ready-receipt");
        let expected = persist_qualified_boot_receipt(&fixture, &receipt_directory);
        let mut ledger = terminal_ledger(&fixture);
        let (events, _recovery, mut native) = transports(&fixture);
        native.times.clear();

        let progress = resume_ready(
            &receipt_directory,
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
            &mut ledger,
            &mut native,
        )
        .unwrap();
        let Progress::Ready { endpoint, receipt } = progress else {
            panic!("terminal native resume did not return readiness")
        };
        assert_eq!(endpoint, expected.endpoint);
        assert_eq!(*receipt, expected);
        assert_eq!(events.borrow().as_slice(), ["observe-native", "keyed-ssh"]);
        assert!(native.times.is_empty());
    }

    #[test]
    fn terminal_resume_stops_incomplete_and_gapped_ledgers_before_native_io() {
        let fixture = fixture();
        let receipt_directory = fixture
            .materialization
            .root
            .parent()
            .unwrap()
            .join("resume-incomplete-receipt");
        persist_qualified_boot_receipt(&fixture, &receipt_directory);

        let fresh = MemoryLedger::default();
        let mut intent_only = MemoryLedger::default();
        let first = intent(
            &fixture.provider.launch,
            &fixture.materialization,
            NativeCall::SetBlue,
        )
        .unwrap();
        intent_only
            .states
            .insert(NativeCall::SetBlue, CallState::Intent(first));
        let mut gapped = MemoryLedger::default();
        seed_complete(&mut gapped, &fixture, NativeCall::SetBlue);
        seed_complete(&mut gapped, &fixture, NativeCall::SendDevicetree);

        for mut ledger in [fresh, intent_only, gapped] {
            let (events, _recovery, mut native) = transports(&fixture);
            let result = resume_ready(
                &receipt_directory,
                &fixture.provider,
                &fixture.materialization,
                &fixture.route,
                &fixture.target,
                &fixture.handoff,
                &mut ledger,
                &mut native,
            );
            assert!(!matches!(result, Ok(Progress::Ready { .. })));
            assert!(events.borrow().is_empty());
        }
    }

    #[test]
    fn terminal_resume_rejects_swapped_bindings_and_changed_live_proof() {
        let fixture = fixture();
        let receipt_directory = fixture
            .materialization
            .root
            .parent()
            .unwrap()
            .join("resume-swapped-receipt");
        persist_qualified_boot_receipt(&fixture, &receipt_directory);

        let reject_without_io = |provider: &Provider,
                                 materialization: &Materialization,
                                 route: &NativeRouteBinding,
                                 target: &TargetIdentity,
                                 handoff: &HandoffReceipt| {
            let mut ledger = terminal_ledger(&fixture);
            let (events, _recovery, mut native) = transports(&fixture);
            assert!(resume_ready(
                &receipt_directory,
                provider,
                materialization,
                route,
                target,
                handoff,
                &mut ledger,
                &mut native,
            )
            .is_err());
            assert!(events.borrow().is_empty());
        };

        let mut provider = fixture.provider.clone();
        provider.source_revision = "f".repeat(40);
        reject_without_io(
            &provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
        );

        let mut materialization = fixture.materialization.clone();
        materialization.boot_payload_sha256 = "f".repeat(64);
        reject_without_io(
            &fixture.provider,
            &materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
        );

        let mut route = fixture.route.clone();
        route.name = "p105-resize-native-swapped".into();
        reject_without_io(
            &fixture.provider,
            &fixture.materialization,
            &route,
            &fixture.target,
            &fixture.handoff,
        );

        let mut target = fixture.target.clone();
        target.location = "0x2110001".into();
        reject_without_io(
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &target,
            &fixture.handoff,
        );

        let handoff = HandoffReceipt::test_receipt(
            fixture.handoff.launch_contract_sha256().into(),
            fixture.handoff.boot_payload_sha256().into(),
            fixture.handoff.entry_ledger_binding_sha256().into(),
            fixture.handoff.entry_ledger_receipt_sha256().into(),
            fixture.handoff.transition_request_sha256().into(),
            "f".repeat(64),
            fixture.handoff.handoff_sha256().into(),
            fixture.handoff.kloader().clone(),
            fixture.handoff.payload().clone(),
            "native-recovery-ibec",
            fixture.handoff.transition_calls(),
            fixture.handoff.recovery().clone(),
        );
        reject_without_io(
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &handoff,
        );

        let mut ledger = terminal_ledger(&fixture);
        let (events, _recovery, mut native) = transports(&fixture);
        native.proof.marker_sha256 = "f".repeat(64);
        assert_eq!(
            resume_ready(
                &receipt_directory,
                &fixture.provider,
                &fixture.materialization,
                &fixture.route,
                &fixture.target,
                &fixture.handoff,
                &mut ledger,
                &mut native,
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        assert_eq!(events.borrow().as_slice(), ["observe-native", "keyed-ssh"]);
    }

    #[test]
    fn unfinished_public_preparation_can_initialize_once_after_restart() {
        let fixture = fixture();
        let mut binding = run_binding(&fixture);
        let root = fixture._temporary.path().join("preparation-resume");
        let lease = run_discovery::open_or_create(&root, &binding.target, RunPurpose::InstallAndQualify).unwrap();
        binding.run_id = lease.run_id().into();
        drop(lease);
        let mut lease = run_discovery::open_or_create(&root, &binding.target, RunPurpose::InstallAndQualify).unwrap();
        let directory = lease.directory().to_owned();
        drop(DurableLedger::open_or_create(&mut lease, &binding).unwrap());
        drop(lease);
        // Once preparation granted a usable context, deleting the ledger
        // must not authorize a fresh native boot.
        std::fs::remove_file(directory.join("native-dispatch-ledger.json")).unwrap();
        let mut lease = run_discovery::open_or_create(&root, &binding.target, RunPurpose::InstallAndQualify).unwrap();
        assert_eq!(DurableLedger::open_or_create(&mut lease, &binding).err().unwrap().code, Code::Refused);
    }

    #[test]
    fn durable_ledger_restarts_at_handoff_and_reopens_the_terminal_prefix() {
        let fixture = fixture();
        let mut binding = run_binding(&fixture);
        let state = fixture._temporary.path().join("dispatch-state");
        let mut lease = run_discovery::open_or_create(
            &state,
            &binding.target,
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        binding.run_id = lease.run_id().into();
        let (events, mut recovery, mut native) = transports(&fixture);

        let mut ledger = DurableLedger::open_or_create(&mut lease, &binding).unwrap();
        assert_eq!(
            DurableLedger::open_or_create(&mut lease, &binding)
                .err()
                .unwrap()
                .code,
            Code::Locked
        );
        let first = dispatch(
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        assert_eq!(
            first,
            Progress::HandoffRequired {
                handoff: Handoff::ConfirmBlueScreen
            }
        );
        drop(ledger);

        let mut ledger = DurableLedger::open_or_create(&mut lease, &binding).unwrap();
        let ready = dispatch(
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        let Progress::Ready { receipt, .. } = ready else {
            panic!("durable dispatcher did not reach native readiness")
        };
        assert_eq!(receipt.calls.len(), CALLS.len());
        let durable_receipt = ledger.receipt_sha256().unwrap().to_owned();
        drop(ledger);

        let mut ledger = DurableLedger::open_or_create(&mut lease, &binding).unwrap();
        assert_eq!(ledger.receipt_sha256().unwrap(), durable_receipt);
        let repeated = dispatch(
            &fixture.provider,
            &fixture.materialization,
            &fixture.route,
            &fixture.target,
            &fixture.handoff,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        assert!(matches!(repeated, Progress::Ready { .. }));
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| event.as_str() == "command:bootx")
                .count(),
            1
        );

        let mut another = run_discovery::open_or_create(
            &fixture._temporary.path().join("other-dispatch-state"),
            &binding.target,
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        assert_eq!(
            DurableLedger::open_or_create(&mut another, &binding)
                .err()
                .unwrap()
                .code,
            Code::DeviceChanged
        );

        drop(ledger);
        fs::remove_file(lease.directory().join("native-dispatch-ledger.json")).unwrap();
        fs::remove_file(
            lease
                .directory()
                .join("native-dispatch-ledger-anchor.json"),
        )
        .unwrap();
        assert_eq!(
            DurableLedger::open_or_create(&mut lease, &binding)
                .err()
                .unwrap()
                .code,
            Code::Refused
        );
        drop(lease);
        let mut resumed = run_discovery::open_or_create(
            &state,
            &binding.target,
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        assert_eq!(resumed.disposition(), RunDisposition::ResumeInstall);
        assert_eq!(
            DurableLedger::open_or_create(&mut resumed, &binding)
                .err()
                .unwrap()
                .code,
            Code::Refused
        );
        let completed = CompletedRunReceipt::for_test(
            binding.run_id.clone(),
            binding.target.clone(),
            resumed.journal_directory().to_owned(),
        );
        resumed.mark_completed(&completed).unwrap();
        assert_eq!(resumed.disposition(), RunDisposition::ResumeQualification);
        assert_eq!(
            DurableLedger::open_or_create(&mut resumed, &binding)
                .err()
                .unwrap()
                .code,
            Code::Refused
        );

        let mut completed_without_ledger = run_discovery::open_or_create(
            &fixture
                ._temporary
                .path()
                .join("completed-without-ledger-state"),
            &binding.target,
            RunPurpose::InstallAndQualify,
        )
        .unwrap();
        let mut completed_binding = binding.clone();
        completed_binding.run_id = completed_without_ledger.run_id().into();
        let completed = CompletedRunReceipt::for_test(
            completed_binding.run_id.clone(),
            completed_binding.target.clone(),
            completed_without_ledger.journal_directory().to_owned(),
        );
        completed_without_ledger.mark_completed(&completed).unwrap();
        assert_eq!(
            DurableLedger::open_or_create(&mut completed_without_ledger, &completed_binding)
                .err()
                .unwrap()
                .code,
            Code::Refused
        );
    }

    #[test]
    fn entry_contract_matches_the_qualified_direct_ibec_evidence() {
        let contract = crate::external_resize::native_provider::test_launch_contract();
        let entry = &contract.description().entry;
        assert_eq!(entry.transition_call_budget, 1);
        assert_eq!(entry.manual_cable_reconnects, 1);
        assert_eq!(entry.kloader.member, "inputs/kloader");
        assert_eq!(
            entry.kloader.sha256,
            "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132"
        );
        assert_eq!(entry.payload.role, "native-recovery-ibec");
        assert_eq!(entry.payload.member, "inputs/iBEC.raw");
        assert_eq!(
            entry.payload.sha256,
            "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
        );
        assert!(!contract
            .description()
            .operations
            .iter()
            .any(|operation| operation == "enter-kdfu" || operation == "send-ibec"));
    }

    #[test]
    fn rejects_swapped_native_endpoint_before_keyed_ssh() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        native.observed.udid = Some("swapped-endpoint".into());
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        reach_blue(&fixture, &mut ledger, &mut recovery, &mut native);
        let error = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(!events.borrow().iter().any(|event| event == "keyed-ssh"));
    }

    #[test]
    fn accepts_the_qualified_296_second_native_identity_window() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        native.times = vec![1_796_310_184, 1_796_310_480, 1_796_310_480];
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        reach_blue(&fixture, &mut ledger, &mut recovery, &mut native);
        let ready = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        let Progress::Ready { receipt, .. } = ready else {
            panic!("qualified host window did not reach native proof")
        };
        assert_eq!(receipt.bootx_at_unix, 1_796_310_184);
        assert_eq!(receipt.native_observed_at_unix, 1_796_310_480);
        assert_eq!(receipt.keyed_endpoint_at_unix, 1_796_310_480);
    }

    #[test]
    fn rejects_a_native_endpoint_observed_after_the_provider_window() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        native.times = vec![1_000, 1_301];
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        reach_blue(&fixture, &mut ledger, &mut recovery, &mut native);
        let error = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(!events.borrow().iter().any(|event| event == "keyed-ssh"));
    }

    #[test]
    fn rejects_keyed_ssh_completed_after_the_provider_window() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        native.times = vec![1_000, 1_299, 1_301];
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        reach_blue(&fixture, &mut ledger, &mut recovery, &mut native);
        let error = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(events.borrow().iter().any(|event| event == "keyed-ssh"));
    }

    #[test]
    fn entry_member_tamper_stops_before_recovery_observation() {
        let fixture = fixture();
        fs::write(
            fixture.materialization.root.join("inputs/iBEC.raw"),
            b"IBEC",
        )
        .unwrap();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn forged_generated_member_receipt_cannot_retain_the_bound_boot_digest() {
        let mut fixture = fixture();
        fixture.materialization.inputs.ramdisk = member(
            &fixture.materialization.root,
            "inputs/ramdisk.dmg",
            0o600,
            b"forged-ramdisk",
        );
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn sealed_handoff_digest_tamper_stops_before_recovery_commands() {
        let mut fixture = fixture();
        let recovery_observation = fixture.handoff.recovery().clone();
        replace_handoff(&mut fixture, "changed".into(), recovery_observation);
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn store_issued_recovery_handoff_enters_the_dispatcher_boundary() {
        let mut fixture = fixture();
        qualify_entry_members(&mut fixture);
        let binding = run_binding(&fixture);
        let entry_directory = fixture
            .materialization
            .root
            .parent()
            .unwrap()
            .join("entry-ledger");
        fs::create_dir(&entry_directory).unwrap();
        fs::set_permissions(&entry_directory, fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = EntryStore::open_or_create(&entry_directory, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
                .unwrap(),
            entry::CallDisposition::Dispatch
        );
        let transition_evidence = "a".repeat(64);
        store
            .observe_call(handle, EntryAction::KloaderIbec, &transition_evidence)
            .unwrap();
        store
            .handoff_required(
                handle,
                &entry::native_handoff_sha256(&request, &transition_evidence).unwrap(),
            )
            .unwrap();
        store
            .observe_native_recovery(
                handle,
                NativeRecoveryObservation {
                    mode: "recovery".into(),
                    product: "Apple Mobile Device (Recovery Mode)".into(),
                    ecid: fixture.target.ecid.clone(),
                    location: fixture.target.location.clone(),
                    chip_id: "8942".into(),
                    board_id: "0a".into(),
                    serial_number: fixture.target.serial_number.clone(),
                    transition_submitted_at_unix: 1_800_000_000,
                    observation_started_at_unix: 1_800_000_010,
                    recovery_observed_at_unix: 1_800_000_019,
                    observation_timeout_seconds: 30,
                },
            )
            .unwrap();
        fixture.handoff = store.native_handoff(handle).unwrap();

        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert_eq!(
            error.message,
            "a native material member changed before dispatch"
        );
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn terminal_entry_reopens_the_persisted_boot_receipt_with_the_same_handoff() {
        let mut fixture = fixture();
        qualify_entry_members(&mut fixture);
        let binding = run_binding(&fixture);
        let run_directory = fixture
            .materialization
            .root
            .parent()
            .unwrap()
            .join("terminal-reopen");
        fs::create_dir(&run_directory).unwrap();
        fs::set_permissions(&run_directory, fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = EntryStore::open_or_create(&run_directory, &binding).unwrap();
        let handle = store.start(Operation::NativeProve).unwrap();
        let request = entry::native_kloader_request(&binding).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbec, &request.sha256)
            .unwrap();
        let transition_evidence = "a".repeat(64);
        store
            .observe_call(handle, EntryAction::KloaderIbec, &transition_evidence)
            .unwrap();
        store
            .handoff_required(
                handle,
                &entry::native_handoff_sha256(&request, &transition_evidence).unwrap(),
            )
            .unwrap();
        store
            .observe_native_recovery(
                handle,
                NativeRecoveryObservation {
                    mode: "recovery".into(),
                    product: "Apple Mobile Device (Recovery Mode)".into(),
                    ecid: fixture.target.ecid.clone(),
                    location: fixture.target.location.clone(),
                    chip_id: "8942".into(),
                    board_id: "0a".into(),
                    serial_number: fixture.target.serial_number.clone(),
                    transition_submitted_at_unix: 1_800_000_000,
                    observation_started_at_unix: 1_800_000_120,
                    recovery_observed_at_unix: 1_800_000_149,
                    observation_timeout_seconds: 30,
                },
            )
            .unwrap();
        let handoff = store.native_handoff(handle).unwrap();
        let receipt = qualified_boot_receipt(&fixture, &handoff);
        let receipt_directory = run_directory.join("native-boot");
        fs::create_dir(&receipt_directory).unwrap();
        fs::set_permissions(&receipt_directory, fs::Permissions::from_mode(0o700)).unwrap();
        persist_boot_receipt(
            &receipt_directory,
            &receipt,
            &fixture.provider,
            &fixture.route,
            &fixture.target,
            &handoff,
        )
        .unwrap();
        let reopened_receipt = open_boot_receipt(
            &receipt_directory,
            &fixture.provider,
            &fixture.route,
            &fixture.target,
            &handoff,
        )
        .unwrap();
        let identity = entry::native_identity(
            &binding,
            &NativeSessionEvidence {
                run_id: binding.run_id.clone(),
                endpoint_udid: fixture
                    .provider
                    .launch
                    .description()
                    .native_endpoint
                    .udid
                    .clone(),
                boot_payload_sha256: fixture.route.boot_payload_sha256.clone(),
                dispatcher_receipt_sha256: reopened_receipt.sha256().into(),
                entry_handoff_ledger_receipt_sha256: handoff.entry_ledger_receipt_sha256().into(),
                host_key_blob_sha256: fixture
                    .route
                    .materialization
                    .host_public
                    .blob_sha256
                    .clone(),
                ssh_config_sha256: "b".repeat(64),
            },
        )
        .unwrap();
        store.ready(handle, identity).unwrap();
        drop(store);

        let store = EntryStore::open_or_create(&run_directory, &binding).unwrap();
        let terminal_handoff = store.native_handoff(handle).unwrap();
        assert_eq!(terminal_handoff, handoff);
        let terminal_receipt = open_boot_receipt(
            &receipt_directory,
            &fixture.provider,
            &fixture.route,
            &fixture.target,
            &terminal_handoff,
        )
        .unwrap();
        assert_eq!(terminal_receipt, receipt);
        let entry::IdentityEvidence::Native(evidence) = store
            .record(handle)
            .unwrap()
            .identity_evidence
            .as_ref()
            .unwrap()
        else {
            panic!("terminal entry did not retain native session evidence")
        };
        assert_eq!(
            evidence.dispatcher_receipt_sha256,
            terminal_receipt.sha256()
        );
        assert_eq!(
            evidence.entry_handoff_ledger_receipt_sha256,
            terminal_handoff.entry_ledger_receipt_sha256()
        );
    }

    #[test]
    fn sealed_handoff_with_a_swapped_recovery_identity_is_rejected() {
        let mut fixture = fixture();
        let transition_evidence = fixture.handoff.transition_evidence_sha256().into();
        let mut recovery_observation = fixture.handoff.recovery().clone();
        recovery_observation.serial_number = "SWAPPED".into();
        replace_handoff(&mut fixture, transition_evidence, recovery_observation);
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn hardlinked_entry_member_stops_before_recovery_observation() {
        let fixture = fixture();
        let member_path = fixture.materialization.root.join("inputs/iBEC.raw");
        let second_name = fixture.materialization.root.join("ibec-hardlink");
        fs::hard_link(&member_path, &second_name).unwrap();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn path_replacement_after_open_is_rejected() {
        let fixture = fixture();
        let moved = fixture.materialization.root.join("opened-ibec");
        let error = read_member_inner(
            &fixture.materialization,
            &fixture.materialization.inputs.ibec_raw,
            Phase::EntryProof,
            |path| {
                fs::rename(path, &moved).unwrap();
                fs::write(path, b"ibec").unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
            },
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert_eq!(
            error.message,
            "a native material member name changed during dispatch"
        );
        assert!(!error.message.contains(PRIVATE_SENTINEL));
    }

    #[test]
    fn ledger_gap_is_rejected_before_recovery_observation() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        seed_complete(&mut ledger, &fixture, NativeCall::SendRamdisk);
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn reordered_receipt_is_rejected_before_recovery_observation() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let receipt = seed_complete(&mut ledger, &fixture, NativeCall::SendRamdisk);
        ledger
            .states
            .insert(NativeCall::SetBlue, CallState::Complete(receipt));
        ledger.states.remove(&NativeCall::SendRamdisk);
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn bootx_completion_with_a_prior_gap_is_rejected_before_native_observation() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        seed_complete(&mut ledger, &fixture, NativeCall::Bootx);
        let error = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn uncertain_bootx_intent_stops_all_later_transport_work() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        for call in CALLS.into_iter().take(CALLS.len() - 1) {
            seed_complete(&mut ledger, &fixture, call);
        }
        let pending = intent(
            &fixture.provider.launch,
            &fixture.materialization,
            NativeCall::Bootx,
        )
        .unwrap();
        ledger
            .states
            .insert(NativeCall::Bootx, CallState::Intent(pending));
        for _ in 0..2 {
            assert_eq!(
                run(
                    &fixture,
                    Confirmations {
                        blue_screen_visible: true,
                    },
                    &mut ledger,
                    &mut recovery,
                    &mut native,
                )
                .unwrap(),
                Progress::InspectionRequired {
                    phase: Phase::Bootx,
                    reason: "a prior bootx call has an uncertain outcome",
                }
            );
        }
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn intent_without_completion_blocks_every_repeat_dispatch() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let pending = intent(
            &fixture.provider.launch,
            &fixture.materialization,
            NativeCall::SetBlue,
        )
        .unwrap();
        ledger
            .states
            .insert(NativeCall::SetBlue, CallState::Intent(pending));
        for _ in 0..2 {
            assert_eq!(
                run(
                    &fixture,
                    Confirmations {
                        blue_screen_visible: false,
                    },
                    &mut ledger,
                    &mut recovery,
                    &mut native,
                )
                .unwrap(),
                Progress::InspectionRequired {
                    phase: Phase::SetBlue,
                    reason: "a prior native call has an uncertain outcome",
                }
            );
        }
        assert!(!events
            .borrow()
            .iter()
            .any(|event| event == "command:bgcolor 0 0 255"));
    }

    #[test]
    fn command_failure_is_fixed_text_and_leaves_a_nonreplayable_intent() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        recovery.fail_command = Some("bgcolor 0 0 255".into());
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        let failed = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        assert_eq!(
            failed,
            Progress::InspectionRequired {
                phase: Phase::SetBlue,
                reason: "the blue-screen command needs inspection",
            }
        );
        assert!(!format!("{failed:?}").contains(PRIVATE_SENTINEL));
        let repeated = run(
            &fixture,
            Confirmations::default(),
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        assert!(matches!(
            repeated,
            Progress::InspectionRequired {
                phase: Phase::SetBlue,
                ..
            }
        ));
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| *event == "command:bgcolor 0 0 255")
                .count(),
            1
        );
    }

    #[test]
    fn uncertain_bootx_disconnect_is_proved_without_a_second_call() {
        let fixture = fixture();
        let (events, mut recovery, mut native) = transports(&fixture);
        recovery.uncertain_bootx = true;
        let mut ledger = MemoryLedger {
            events: events.clone(),
            ..MemoryLedger::default()
        };
        reach_blue(&fixture, &mut ledger, &mut recovery, &mut native);
        let ready = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        let Progress::Ready { receipt, .. } = ready else {
            panic!("uncertain bootx did not reach proof")
        };
        assert_eq!(
            receipt.calls.last().unwrap().outcome,
            CallOutcome::BootxTransportUnknown
        );
        let repeated = run(
            &fixture,
            Confirmations {
                blue_screen_visible: true,
            },
            &mut ledger,
            &mut recovery,
            &mut native,
        )
        .unwrap();
        assert!(matches!(repeated, Progress::Ready { .. }));
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| *event == "command:bootx")
                .count(),
            1
        );
    }
}
