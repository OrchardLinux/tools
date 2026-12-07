//! Typed, replay-safe dispatch for the qualified P105 native recovery route.
//!
//! Device transports stay behind injected traits. The caller owns durable
//! storage for [`CallIntent`] and [`CallReceipt`]. Once an intent exists, this
//! module never repeats that call without a matching completion receipt.
use super::entry::HandoffReceipt;
use super::journal::MemberReceipt;
use super::native_materialization::Materialization;
use super::native_provider::{launch_description_sha256, LaunchContract, Member, NativeEndpoint};
use orchard_cache::{Code, Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;

const READY_KIND: &str = "resize-hfs.native-launch-terminal.v2";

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

const CALLS: [NativeCall; 8] = [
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
}

enum Gate {
    Invoke,
    Done(CallReceipt),
    Inspection(Progress),
}

/// Runs until native recovery is proven or one explicit stop is reached.
#[allow(clippy::too_many_arguments)]
pub fn dispatch<L, R, N>(
    contract: &LaunchContract,
    materialization: &Materialization,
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
    let (entry, recovery_identity) = validate_bindings(contract, materialization, target, handoff)?;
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
    if let Some(progress) = audit_ledger(contract, materialization, ledger)? {
        return Ok(progress);
    }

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
        &contract.description.recovery.preflight.loadaddr,
        Phase::RecoveryPreflight,
    )?;
    require_getenv(
        recovery,
        contract,
        "ramdisk-size",
        &contract.description.recovery.preflight.ramdisk_size,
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
    )? {
        return Ok(progress);
    }

    let drain_intent = intent(contract, materialization, NativeCall::DrainConsole)?;
    match gate(ledger, &drain_intent, Phase::DrainConsole)? {
        Gate::Invoke => {
            let result = match recovery.drain_console(&contract.description.recovery.console_drain)
            {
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
        &contract.description.recovery.final_loadaddr,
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
                Duration::from_secs(contract.description.recovery.command_timeout_seconds);
            let outcome =
                match recovery.command(&contract.description.recovery.bootx.command, timeout) {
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
    let endpoint = expected_endpoint(target, &contract.description.native_endpoint);
    let observed = match native.observe_endpoint(Duration::from_secs(
        contract
            .description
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
        Duration::from_secs(contract.description.native_endpoint.ssh_timeout_seconds),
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
    let receipt = BootReceipt {
        kind: READY_KIND.into(),
        schema: 2,
        launch_contract_sha256: contract.sha256.clone(),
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
    };
    Ok(Progress::Ready {
        endpoint,
        receipt: Box::new(receipt),
    })
}

fn validate_bindings(
    contract: &LaunchContract,
    materialization: &Materialization,
    target: &TargetIdentity,
    handoff: &HandoffReceipt,
) -> Result<(EntryProof, UsbIdentity)> {
    if contract.description.kind != "resize-hfs.native-launcher-description.v2"
        || contract.description.schema != 2
        || contract.description.automatic_retry
        || contract.description.entry.transition_call_budget != 1
        || contract.description.entry.manual_cable_reconnects != 1
        || contract.description.entry.payload.role != "native-recovery-ibec"
        || contract.description.recovery.bootx.call_budget != 1
        || contract.description.native_endpoint.proof_clock != "host-unix-seconds"
        || contract
            .description
            .native_endpoint
            .bootx_to_keyed_endpoint_seconds_maximum
            != 300
        || !sha256_text(&contract.sha256)
        || !sha256_text(&materialization.boot_payload_sha256)
    {
        return Err(Error::new(
            Code::Format,
            "the provider launch contract is not dispatchable",
        ));
    }
    if launch_description_sha256(&contract.description)? != contract.sha256 {
        return Err(Error::new(
            Code::Format,
            "the provider launch contract digest differs from its description",
        ));
    }
    validate_target(target)?;
    let members = &contract.description.input_members;
    if members.ios_kloader != materialization.inputs.ios_kloader.path
        || members.ibss_raw != materialization.inputs.ibss_raw.path
        || members.ibec_raw != materialization.inputs.ibec_raw.path
        || members.ramdisk != materialization.inputs.ramdisk.path
        || members.devicetree_img3 != materialization.inputs.devicetree_img3.path
        || members.kernelcache_img3 != materialization.inputs.kernelcache_img3.path
        || members.recovery_marker != materialization.inputs.recovery_marker.path
        || contract.description.entry.kloader.member != materialization.inputs.ios_kloader.path
        || contract.description.entry.kloader.size != materialization.inputs.ios_kloader.bytes
        || contract.description.entry.kloader.sha256 != materialization.inputs.ios_kloader.sha256
        || contract.description.entry.payload.member != materialization.inputs.ibec_raw.path
        || contract.description.entry.payload.size != materialization.inputs.ibec_raw.bytes
        || contract.description.entry.payload.sha256 != materialization.inputs.ibec_raw.sha256
        || contract.description.native_endpoint.marker_member
            != materialization.inputs.recovery_marker.path
        || contract.description.recovery.loads.len() != 3
        || contract.description.recovery.loads[0].member != materialization.inputs.ramdisk.path
        || contract.description.recovery.loads[1].member
            != materialization.inputs.devicetree_img3.path
        || contract.description.recovery.loads[2].member
            != materialization.inputs.kernelcache_img3.path
        || materialization.host_key.path != "etc/ssh/ssh_host_ed25519_key.pub"
    {
        return Err(Error::new(
            Code::Format,
            "the native materialization differs from the provider launch members",
        ));
    }
    if handoff.launch_contract_sha256() != contract.sha256
        || handoff.boot_payload_sha256() != materialization.boot_payload_sha256
        || !sha256_text(handoff.entry_ledger_binding_sha256())
        || !sha256_text(handoff.entry_ledger_receipt_sha256())
        || !sha256_text(handoff.transition_request_sha256())
        || !sha256_text(handoff.transition_evidence_sha256())
        || !sha256_text(handoff.handoff_sha256())
        || handoff.kloader() != &MemberReceipt::from(&materialization.inputs.ios_kloader)
        || handoff.payload() != &MemberReceipt::from(&materialization.inputs.ibec_raw)
        || handoff.payload_role() != contract.description.entry.payload.role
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
    Ok((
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
        },
        recovery,
    ))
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
    let identity = &contract.description.entry.identity;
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
    let recovery = &contract.description.recovery;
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
        launch_contract_sha256: contract.sha256.clone(),
        boot_payload_sha256: materialization.boot_payload_sha256.clone(),
        call,
        call_budget: 1,
        member,
        command,
        timeout_milliseconds,
    })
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
) -> Result<Option<Progress>> {
    enum Frontier {
        CompletedPrefix,
        Intent,
        Fresh,
    }

    let mut frontier = Frontier::CompletedPrefix;
    for call in CALLS {
        let expected = intent(contract, materialization, call)?;
        let state = match ledger.state(call) {
            Ok(state) => state,
            Err(_) => {
                return Ok(Some(inspection(
                    Phase::Ledger,
                    "the native call ledger needs inspection",
                )))
            }
        };
        match (&frontier, state) {
            (Frontier::CompletedPrefix, CallState::Complete(receipt)) => {
                validate_receipt(&receipt, &expected)?;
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
    Ok(None)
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
) -> Result<Option<Progress>>
where
    L: Ledger,
    R: RecoveryTransport,
{
    require_getenv(
        recovery,
        contract,
        "loadaddr",
        &contract.description.recovery.preflight.loadaddr,
        send_phase,
    )?;
    let payload = read_member(materialization, member, send_phase)?;
    let send_intent = intent(contract, materialization, send_call)?;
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
    let load = &contract.description.recovery.loads[load_index];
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
        Duration::from_secs(contract.description.recovery.getenv_timeout_seconds),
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
        || proof.mounts != contract.description.native_endpoint.mounts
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
            .description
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
    file.by_ref()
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
    use crate::external_resize::native_materialization::Inputs;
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
        contract: LaunchContract,
        materialization: Materialization,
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
        let materialization = Materialization {
            root,
            provider_index: receipt("index"),
            provider_archive: receipt("archive"),
            manifest_sha256: "c".repeat(64),
            request_sha256: "d".repeat(64),
            client_public_sha256: "e".repeat(64),
            client_blob_sha256: "f".repeat(64),
            host_public_sha256: host_key.sha256.clone(),
            host_public_blob_sha256: "1".repeat(64),
            host_key,
            inputs,
            boot_payload_sha256: "b".repeat(64),
        };
        let mut contract = crate::external_resize::native_provider::test_launch_contract();
        contract.description.entry.kloader.size = materialization.inputs.ios_kloader.bytes;
        contract.description.entry.kloader.sha256 =
            materialization.inputs.ios_kloader.sha256.clone();
        contract.description.entry.payload.size = materialization.inputs.ibec_raw.bytes;
        contract.description.entry.payload.sha256 = materialization.inputs.ibec_raw.sha256.clone();
        contract.sha256 = launch_description_sha256(&contract.description).unwrap();
        let target = TargetIdentity {
            ecid: "000001f5e41c7da8".into(),
            location: "0x2110000".into(),
            serial_number: "F4KJQ5SNF195".into(),
        };
        let handoff = HandoffReceipt::test_receipt(
            contract.sha256.clone(),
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
                recovery_observed_at_unix: 1_800_000_019,
                observation_timeout_seconds: 30,
            },
        );
        Fixture {
            _temporary: temporary,
            contract,
            materialization,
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
                "filesize" => Ok(match self.sends {
                    1 => "0x200005c",
                    2 => "0x13870",
                    3 => "0xa3badc",
                    _ => return Err(Error::new(Code::Usb, PRIVATE_SENTINEL)),
                }
                .into()),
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
            &fixture.contract.description.native_endpoint,
        );
        (
            events.clone(),
            FakeRecovery {
                events: events.clone(),
                sends: 0,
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
                    mounts: fixture.contract.description.native_endpoint.mounts.clone(),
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
            &fixture.contract,
            &fixture.materialization,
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
        let call_intent = intent(&fixture.contract, &fixture.materialization, call).unwrap();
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
            fixture.contract.description.native_endpoint.udid
        );
        assert_eq!(receipt.calls.len(), CALLS.len());
        assert_eq!(receipt.entry.transition_calls, 1);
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
    fn entry_contract_matches_the_qualified_direct_ibec_evidence() {
        let contract = crate::external_resize::native_provider::test_launch_contract();
        let entry = &contract.description.entry;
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
            .description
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
    fn launch_description_tamper_with_a_stale_digest_is_rejected() {
        let mut fixture = fixture();
        fixture
            .contract
            .description
            .operations
            .push("tampered-operation".into());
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
            "the provider launch contract digest differs from its description"
        );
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
            &fixture.contract,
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
            &fixture.contract,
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
