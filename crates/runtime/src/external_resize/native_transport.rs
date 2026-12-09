//! Production USB and keyed-SSH adapters for the native recovery dispatcher.

use super::native_dispatch::{
    BulkOutcome, CommandOutcome, ConsoleDrainResult, NativeEndpointIdentity, NativeSshProof,
    NativeTransport, RecoveryTransport, TargetIdentity, UsbIdentity,
};
use super::native_provider::{ConsoleDrain, NativeEndpoint};
use super::transport::{AdmittedSshTransport, RecoveryEndpoint, SshTransport, TransportEvidence};
use base64::Engine;
use orchard_cache::{Code, Error, Result};
use orchard_device::host::RecoveryMode;
use orchard_usb::recovery::{ConsoleDrainOutcome, ConsoleDrainRequest};
use orchard_usb::{Device, Discovery, Host, Mode, Sent};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_WAIT: Duration = Duration::from_secs(3_600);
const POLL: Duration = Duration::from_millis(50);

/// The bounded iBoot recovery handle used by the native dispatcher.
///
/// The caller obtains the inner handle from its target-locked device session
/// and retains that session until dispatch finishes.
pub struct Recovery {
    inner: Box<dyn RecoveryMode>,
}

impl Recovery {
    pub fn new(inner: Box<dyn RecoveryMode>) -> Self {
        Self { inner }
    }
}

impl RecoveryTransport for Recovery {
    fn getenv(&mut self, name: &str, timeout: Duration) -> Result<String> {
        require_timeout(timeout, "recovery getenv")?;
        self.inner
            .getenv(name, timeout)
            .map_err(orchard_device::usb::error)
    }

    fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        require_timeout(timeout, "recovery send")?;
        self.inner
            .send(payload, timeout)
            .map_err(orchard_device::usb::error)
    }

    fn command(&mut self, command: &str, timeout: Duration) -> Result<CommandOutcome> {
        require_timeout(timeout, "recovery command")?;
        self.inner
            .command(command, timeout)
            .map(|sent| match sent {
                Sent::Acknowledged => CommandOutcome::Acknowledged,
                Sent::Unconfirmed => CommandOutcome::TransportDisconnected,
            })
            .map_err(orchard_device::usb::error)
    }

    fn drain_console(&mut self, contract: &ConsoleDrain) -> Result<ConsoleDrainResult> {
        if contract.required_bytes != 0 {
            return Err(format_error(
                "the qualified native console drain must require no bytes",
            ));
        }
        let bytes_maximum = usize::try_from(contract.bytes_maximum).map_err(|_| {
            Error::new(
                Code::TooLarge,
                "the native console drain byte limit does not fit this host",
            )
        })?;
        let timeout = Duration::from_millis(contract.timeout_milliseconds);
        require_timeout(timeout, "recovery console drain")?;
        if bytes_maximum == 0 {
            return Err(Error::new(
                Code::InvalidInput,
                "the native console drain byte limit is zero",
            ));
        }
        let drained = self
            .inner
            .drain_console(ConsoleDrainRequest {
                interface: contract.interface,
                input_alt: contract.input_alt,
                output_alt: contract.output_alt,
                bulk_in_endpoint: contract.bulk_in_endpoint,
                bytes_maximum,
                timeout,
            })
            .map_err(orchard_device::usb::error)?;
        Ok(ConsoleDrainResult {
            data: drained.data,
            bulk: match drained.outcome {
                ConsoleDrainOutcome::Complete => BulkOutcome::Complete,
                ConsoleDrainOutcome::TimedOut => BulkOutcome::TimedOut,
            },
            // orchard-usb returns success only after selecting the input
            // alternate, restoring the output alternate and releasing the
            // interface.
            interface_in_ok: true,
            interface_out_ok: true,
            release_ok: true,
        })
    }
}

trait ProofIo {
    fn prove(
        &mut self,
        endpoint: &NativeEndpointIdentity,
        host_public_key: &[u8],
        expected_marker: &[u8],
        timeout: Duration,
    ) -> Result<NativeSshProof>;

    fn take_admitted_session(&mut self) -> Option<AdmittedNativeSession> {
        None
    }
}

struct ProcessProof {
    records: PathBuf,
    orchard_program: PathBuf,
    identity: PathBuf,
    run_id: String,
    ecid: u64,
    contract: NativeEndpoint,
    admitted: Option<AdmittedNativeSession>,
}

/// The exact provider-pinned SSH session admitted by [`Native`].
///
/// A caller consumes this after the dispatcher reaches `Ready`. The retained
/// session and public evidence let the entry ledger bind the same admission
/// without opening another SSH connection.
#[derive(Debug)]
pub struct AdmittedNativeSession {
    transport: AdmittedSshTransport,
}

impl AdmittedNativeSession {
    pub fn transport(&self) -> &AdmittedSshTransport {
        &self.transport
    }

    pub fn evidence(&self) -> &TransportEvidence {
        self.transport.evidence()
    }

    pub fn into_transport(self) -> AdmittedSshTransport {
        self.transport
    }

    pub fn into_parts(self) -> (AdmittedSshTransport, TransportEvidence) {
        let evidence = self.transport.evidence().clone();
        (self.transport, evidence)
    }
}

/// Observes the transaction-bound normal-mode endpoint and proves it through
/// the provider-pinned native SSH host key.
pub struct Native {
    discovery: Box<dyn Discovery>,
    proof: Box<dyn ProofIo>,
    expected: NativeEndpointIdentity,
    clock: fn() -> Result<i64>,
    proof_attempted: bool,
}

impl Native {
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        records: &Path,
        orchard_program: &Path,
        identity: &Path,
        run_id: &str,
        target: &TargetIdentity,
        contract: &NativeEndpoint,
    ) -> Result<Self> {
        validate_process_inputs(run_id, target, contract)?;
        let ecid = u64::from_str_radix(&target.ecid, 16)
            .map_err(|_| format_error("the native target ECID is invalid"))?;
        let expected = NativeEndpointIdentity {
            transport: contract.transport.clone(),
            udid: contract.udid.clone(),
            product: contract.product.clone(),
            port: contract.port,
            location: target.location.clone(),
        };
        Ok(Self {
            discovery: Box::new(Host),
            proof: Box::new(ProcessProof {
                records: records.to_owned(),
                orchard_program: orchard_program.to_owned(),
                identity: identity.to_owned(),
                run_id: run_id.to_owned(),
                ecid,
                contract: contract.clone(),
                admitted: None,
            }),
            expected,
            clock: unix_time,
            proof_attempted: false,
        })
    }

    /// Takes the session admitted during the keyed proof. This succeeds once
    /// and never repeats admission.
    pub fn take_admitted_session(&mut self) -> Result<AdmittedNativeSession> {
        if !self.proof_attempted {
            return Err(Error::new(
                Code::Refused,
                "the native keyed SSH proof has not run",
            ));
        }
        self.proof
            .take_admitted_session()
            .ok_or_else(|| Error::new(Code::Refused, "the native keyed SSH session is unavailable"))
    }

    #[cfg(test)]
    fn with_parts(
        discovery: Box<dyn Discovery>,
        proof: Box<dyn ProofIo>,
        expected: NativeEndpointIdentity,
        clock: fn() -> Result<i64>,
    ) -> Self {
        Self {
            discovery,
            proof,
            expected,
            clock,
            proof_attempted: false,
        }
    }
}

impl NativeTransport for Native {
    fn unix_time(&mut self) -> Result<i64> {
        (self.clock)()
    }

    fn observe_endpoint(&mut self, timeout: Duration) -> Result<Option<UsbIdentity>> {
        observe_endpoint(self.discovery.as_mut(), &self.expected, timeout)
    }

    fn keyed_ssh_proof(
        &mut self,
        endpoint: &NativeEndpointIdentity,
        host_public_key: &[u8],
        expected_marker: &[u8],
        timeout: Duration,
    ) -> Result<NativeSshProof> {
        if endpoint != &self.expected {
            return Err(Error::new(
                Code::DeviceChanged,
                "the keyed native endpoint differs from the observed endpoint",
            ));
        }
        if self.proof_attempted {
            return Err(Error::new(
                Code::Refused,
                "the native keyed SSH proof was already attempted",
            ));
        }
        self.proof_attempted = true;
        self.proof
            .prove(endpoint, host_public_key, expected_marker, timeout)
    }
}

impl ProofIo for ProcessProof {
    fn prove(
        &mut self,
        endpoint: &NativeEndpointIdentity,
        host_public_key: &[u8],
        expected_marker: &[u8],
        timeout: Duration,
    ) -> Result<NativeSshProof> {
        require_timeout(timeout, "native keyed SSH proof")?;
        if endpoint.transport != "usbmux"
            || endpoint.udid != self.contract.udid
            || endpoint.product != self.contract.product
            || endpoint.port != self.contract.port
            || endpoint.port != 22
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the keyed native endpoint differs from its provider contract",
            ));
        }
        let host_key = normalized_host_key(host_public_key)?;
        let marker_path = absolute_remote_path(&self.contract.marker_path, "native marker path")?;
        let mounts_command =
            absolute_remote_path(&self.contract.mounts_command, "native mounts command")?;
        if expected_marker.is_empty() || expected_marker.len() > 64 << 10 {
            return Err(Error::new(
                Code::TooLarge,
                "the native recovery marker has an invalid byte count",
            ));
        }
        let deadline = deadline(timeout, "native keyed SSH proof")?;
        let transport = SshTransport::native_recovery(
            &self.records,
            self.ecid,
            &self.run_id,
            RecoveryEndpoint::UsbMux {
                udid: endpoint.udid.clone(),
            },
            &self.orchard_program,
            &self.identity,
            &host_key,
        )?;
        let pinned = transport.admit_pinned_session(remaining(deadline)?)?;
        let evidence = pinned.evidence().clone();
        let expected_blob = host_key_blob_sha256(host_public_key)?;
        if evidence.host_key_blob_sha256 != expected_blob {
            return Err(Error::new(
                Code::DeviceChanged,
                "the admitted native SSH host key differs from the materialization",
            ));
        }

        let marker = pinned.command(
            &format!("set -eu; /bin/cat -- {marker_path}"),
            remaining(deadline)?,
        )?;
        if !marker.stderr.is_empty() || marker.stdout != expected_marker {
            return Err(Error::new(
                Code::DeviceChanged,
                "the native recovery marker differs from the materialized marker",
            ));
        }
        let mounts = pinned.command(&mounts_command, remaining(deadline)?)?;
        if !mounts.stderr.is_empty() {
            return Err(Error::new(
                Code::Refused,
                "the native mounts command wrote an unexpected diagnostic",
            ));
        }
        let proof = NativeSshProof {
            marker_sha256: sha256(expected_marker),
            host_key_sha256: sha256(host_public_key),
            mounts: parse_mounts(&mounts.stdout)?,
        };
        self.admitted = Some(AdmittedNativeSession { transport: pinned });
        Ok(proof)
    }

    fn take_admitted_session(&mut self) -> Option<AdmittedNativeSession> {
        self.admitted.take()
    }
}

fn observe_endpoint(
    discovery: &mut dyn Discovery,
    expected: &NativeEndpointIdentity,
    timeout: Duration,
) -> Result<Option<UsbIdentity>> {
    require_timeout(timeout, "native endpoint observation")?;
    let deadline = deadline(timeout, "native endpoint observation")?;
    loop {
        let mut found = discovery
            .list()
            .map_err(orchard_device::usb::error)?
            .into_iter()
            .filter(|device| device.mode == Mode::Normal && device.location == expected.location);
        let first = found.next();
        if found.next().is_some() {
            return Err(Error::new(
                Code::Ambiguous,
                "more than one normal-mode endpoint appeared at the target USB location",
            ));
        }
        if let Some(device) = first {
            return Ok(Some(project_usb_identity(device)));
        }
        let Some(wait) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(None);
        };
        std::thread::sleep(wait.min(POLL));
    }
}

fn project_usb_identity(device: Device) -> UsbIdentity {
    UsbIdentity {
        mode: device.mode.as_str().into(),
        product: device.product.unwrap_or_default(),
        ecid: None,
        location: device.location,
        chip_id: None,
        board_id: None,
        serial_number: None,
        udid: device.identity.udid,
    }
}

fn validate_process_inputs(
    run_id: &str,
    target: &TargetIdentity,
    contract: &NativeEndpoint,
) -> Result<()> {
    if !canonical_uuid(run_id)
        || target.ecid.len() != 16
        || target.ecid == "0000000000000000"
        || !lower_hex(&target.ecid)
        || !valid_location(&target.location)
        || contract.transport != "usbmux"
        || contract.port != 22
        || contract.location_policy != "run-target"
        || contract.proof_clock != "host-unix-seconds"
        || !valid_udid(&contract.udid)
        || contract.product.is_empty()
        || contract.product.len() > 255
        || contract.observation_timeout_seconds == 0
        || contract.observation_timeout_seconds > MAX_WAIT.as_secs()
        || contract.ssh_timeout_seconds == 0
        || contract.ssh_timeout_seconds > MAX_WAIT.as_secs()
        || contract.bootx_to_keyed_endpoint_seconds_maximum == 0
    {
        return Err(format_error(
            "the native transport inputs differ from the qualified P105 contract",
        ));
    }
    absolute_remote_path(&contract.marker_path, "native marker path")?;
    absolute_remote_path(&contract.mounts_command, "native mounts command")?;
    Ok(())
}

fn normalized_host_key(bytes: &[u8]) -> Result<String> {
    if bytes.len() != 106 {
        return Err(format_error(
            "the native SSH host public key has the wrong byte count",
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format_error("the native SSH host public key is not UTF-8"))?;
    if !text.ends_with('\n') || text[..text.len() - 1].contains('\n') {
        return Err(format_error(
            "the native SSH host public key is not one newline-terminated line",
        ));
    }
    let mut words = text.trim_end_matches('\n').split(' ');
    let algorithm = words.next();
    let blob = words.next();
    let comment = words.next();
    if algorithm != Some("ssh-ed25519")
        || blob.is_none_or(|value| {
            value.len() != 68
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
        })
        || comment.is_none_or(|value| {
            value
                .strip_prefix("orchard-p105-host-")
                .is_none_or(|suffix| suffix.len() != 6 || !lower_hex(suffix))
        })
        || words.next().is_some()
    {
        return Err(format_error(
            "the native SSH host public key is not the qualified ed25519 line",
        ));
    }
    let blob = blob.expect("the host-key blob was validated");
    validate_host_key_blob(blob)?;
    Ok(format!("ssh-ed25519 {blob}"))
}

fn host_key_blob_sha256(bytes: &[u8]) -> Result<String> {
    let normalized = normalized_host_key(bytes)?;
    let blob = normalized
        .split_once(' ')
        .map(|(_, blob)| blob)
        .expect("the normalized key contains its blob");
    let decoded = decode_host_key_blob(blob)?;
    Ok(sha256(&decoded))
}

fn validate_host_key_blob(encoded: &str) -> Result<()> {
    decode_host_key_blob(encoded).map(|_| ())
}

fn decode_host_key_blob(encoded: &str) -> Result<Vec<u8>> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| format_error("the native SSH host public key blob is invalid"))?;
    if decoded.len() != 51
        || decoded.get(0..4) != Some(11_u32.to_be_bytes().as_slice())
        || decoded.get(4..15) != Some(b"ssh-ed25519")
        || decoded.get(15..19) != Some(32_u32.to_be_bytes().as_slice())
        || base64::engine::general_purpose::STANDARD.encode(&decoded) != encoded
    {
        return Err(format_error(
            "the native SSH host public key is not an exact ed25519 blob",
        ));
    }
    Ok(decoded)
}

fn parse_mounts(bytes: &[u8]) -> Result<Vec<[String; 3]>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format_error("the native mounts output is not UTF-8"))?;
    let mut mounts = Vec::new();
    let mut targets = BTreeSet::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let (source, mounted) = line
            .split_once(" on ")
            .ok_or_else(|| format_error("the native mounts output has an invalid line"))?;
        let (target, options) = mounted
            .strip_suffix(')')
            .and_then(|value| value.rsplit_once(" ("))
            .ok_or_else(|| format_error("the native mounts output has invalid options"))?;
        let filesystem = options
            .split(',')
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format_error("the native mount has no filesystem type"))?;
        if !mount_field(source) || !mount_field(target) || !mount_field(filesystem) {
            return Err(format_error(
                "the native mounts output contains an invalid field",
            ));
        }
        if !targets.insert(target.to_owned()) {
            return Err(format_error(
                "the native mounts output repeats a mount point",
            ));
        }
        mounts.push([source.into(), target.into(), filesystem.into()]);
    }
    if mounts.is_empty() {
        return Err(format_error("the native mounts output is empty"));
    }
    Ok(mounts)
}

fn mount_field(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.bytes().all(|byte| {
            byte == b'/'
                || byte == b'-'
                || byte == b'_'
                || byte == b'.'
                || byte.is_ascii_alphanumeric()
        })
}

fn absolute_remote_path<'a>(value: &'a str, name: &str) -> Result<&'a str> {
    if !value.starts_with('/')
        || value.len() > 255
        || value.split('/').skip(1).any(|component| {
            component.is_empty()
                || component == "."
                || component == ".."
                || !component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    {
        return Err(format_error(format!("the {name} is invalid")));
    }
    Ok(value)
}

fn require_timeout(timeout: Duration, action: &str) -> Result<()> {
    if timeout.is_zero() || timeout > MAX_WAIT {
        Err(Error::new(
            Code::InvalidInput,
            format!("the {action} deadline is invalid"),
        ))
    } else {
        Ok(())
    }
}

fn deadline(timeout: Duration, action: &str) -> Result<Instant> {
    require_timeout(timeout, action)?;
    Instant::now().checked_add(timeout).ok_or_else(|| {
        Error::new(
            Code::InvalidInput,
            format!("the {action} deadline overflowed"),
        )
    })
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| Error::new(Code::Timeout, "the native transport deadline expired"))
}

fn unix_time() -> Result<i64> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::new(Code::Io, "the host clock is before the Unix epoch"))?
        .as_secs();
    i64::try_from(seconds).map_err(|_| {
        Error::new(
            Code::TooLarge,
            "the host Unix time does not fit a signed value",
        )
    })
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

fn valid_location(value: &str) -> bool {
    value
        .strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && lower_hex(hex))
}

fn valid_udid(value: &str) -> bool {
    value.len() == 40 && lower_hex(value)
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::transport::{CommandOutcome as SshCommandOutcome, SshRunner};
    use orchard_usb::recovery::ConsoleDrainResult as UsbConsoleDrainResult;
    use orchard_usb::{Error as UsbError, Identity};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::rc::Rc;

    struct FakeRecovery {
        calls: Rc<RefCell<Vec<String>>>,
        command: Sent,
        drain: UsbConsoleDrainResult,
    }

    impl RecoveryMode for FakeRecovery {
        fn send(&mut self, image: &[u8], timeout: Duration) -> std::result::Result<(), UsbError> {
            self.calls
                .borrow_mut()
                .push(format!("send:{}:{}", image.len(), timeout.as_millis()));
            Ok(())
        }

        fn command(
            &mut self,
            command: &str,
            timeout: Duration,
        ) -> std::result::Result<Sent, UsbError> {
            self.calls
                .borrow_mut()
                .push(format!("command:{command}:{}", timeout.as_millis()));
            Ok(self.command)
        }

        fn getenv(
            &mut self,
            name: &str,
            timeout: Duration,
        ) -> std::result::Result<String, UsbError> {
            self.calls
                .borrow_mut()
                .push(format!("getenv:{name}:{}", timeout.as_millis()));
            Ok("value".into())
        }

        fn drain_console(
            &mut self,
            request: ConsoleDrainRequest,
        ) -> std::result::Result<UsbConsoleDrainResult, UsbError> {
            self.calls.borrow_mut().push(format!(
                "drain:{}:{}:{}:{}:{}:{}",
                request.interface,
                request.input_alt,
                request.output_alt,
                request.bulk_in_endpoint,
                request.bytes_maximum,
                request.timeout.as_millis()
            ));
            Ok(self.drain.clone())
        }
    }

    fn console() -> ConsoleDrain {
        ConsoleDrain {
            interface: 1,
            input_alt: 1,
            output_alt: 0,
            bulk_in_endpoint: 0x81,
            bytes_maximum: 4096,
            timeout_milliseconds: 250,
            required_bytes: 0,
        }
    }

    #[test]
    fn recovery_adapter_preserves_every_bound_and_outcome() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut recovery = Recovery::new(Box::new(FakeRecovery {
            calls: calls.clone(),
            command: Sent::Unconfirmed,
            drain: UsbConsoleDrainResult {
                data: Vec::new(),
                outcome: ConsoleDrainOutcome::TimedOut,
            },
        }));
        assert_eq!(
            recovery
                .getenv("loadaddr", Duration::from_millis(100))
                .unwrap(),
            "value"
        );
        recovery
            .send(b"payload", Duration::from_millis(200))
            .unwrap();
        assert_eq!(
            recovery
                .command("bootx", Duration::from_millis(300))
                .unwrap(),
            CommandOutcome::TransportDisconnected
        );
        let drained = recovery.drain_console(&console()).unwrap();
        assert_eq!(drained.bulk, BulkOutcome::TimedOut);
        assert!(drained.data.is_empty());
        assert!(drained.interface_in_ok && drained.interface_out_ok && drained.release_ok);
        assert_eq!(
            *calls.borrow(),
            vec![
                "getenv:loadaddr:100",
                "send:7:200",
                "command:bootx:300",
                "drain:1:1:0:129:4096:250",
            ]
        );
    }

    #[test]
    fn recovery_adapter_refuses_unbounded_or_changed_console_contracts() {
        let mut recovery = Recovery::new(Box::new(FakeRecovery {
            calls: Rc::new(RefCell::new(Vec::new())),
            command: Sent::Acknowledged,
            drain: UsbConsoleDrainResult {
                data: Vec::new(),
                outcome: ConsoleDrainOutcome::Complete,
            },
        }));
        assert_eq!(
            recovery.send(b"x", Duration::ZERO).unwrap_err().code,
            Code::InvalidInput
        );
        let mut changed = console();
        changed.required_bytes = 1;
        assert_eq!(
            recovery.drain_console(&changed).unwrap_err().code,
            Code::Format
        );
        changed = console();
        changed.bytes_maximum = 0;
        assert_eq!(
            recovery.drain_console(&changed).unwrap_err().code,
            Code::InvalidInput
        );
    }

    struct FakeDiscovery {
        lists: VecDeque<Vec<Device>>,
    }

    impl Discovery for FakeDiscovery {
        fn list(&mut self) -> std::result::Result<Vec<Device>, UsbError> {
            Ok(self.lists.pop_front().unwrap_or_default())
        }
    }

    fn endpoint() -> NativeEndpointIdentity {
        NativeEndpointIdentity {
            transport: "usbmux".into(),
            udid: "af73dd5a34c97619915b3befa86654b54b97b1be".into(),
            product: "Apple Mobile Device (Recovery Mode)".into(),
            port: 22,
            location: "0x2110000".into(),
        }
    }

    fn device(location: &str, udid: &str) -> Device {
        Device {
            mode: Mode::Normal,
            system: None,
            location: location.into(),
            product: Some(endpoint().product),
            identity: Identity {
                udid: Some(udid.into()),
                ..Identity::default()
            },
        }
    }

    #[test]
    fn endpoint_observation_waits_for_the_target_location_and_projects_identity() {
        let other = device("0x2220000", "1111111111111111111111111111111111111111");
        let expected = device("0x2110000", &endpoint().udid);
        let mut discovery = FakeDiscovery {
            lists: VecDeque::from([vec![other], vec![expected]]),
        };
        let found = observe_endpoint(&mut discovery, &endpoint(), Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(found.mode, "normal");
        assert_eq!(found.location, "0x2110000");
        assert_eq!(found.udid.as_deref(), Some(endpoint().udid.as_str()));
        assert_eq!(
            observe_endpoint(&mut discovery, &endpoint(), Duration::ZERO)
                .unwrap_err()
                .code,
            Code::InvalidInput
        );
    }

    struct FakeProof {
        calls: Rc<Cell<usize>>,
    }

    impl ProofIo for FakeProof {
        fn prove(
            &mut self,
            _endpoint: &NativeEndpointIdentity,
            host_public_key: &[u8],
            expected_marker: &[u8],
            _timeout: Duration,
        ) -> Result<NativeSshProof> {
            self.calls.set(self.calls.get() + 1);
            Ok(NativeSshProof {
                marker_sha256: sha256(expected_marker),
                host_key_sha256: sha256(host_public_key),
                mounts: vec![["/dev/md0".into(), "/".into(), "hfs".into()]],
            })
        }
    }

    struct RetainedProof {
        admitted: Option<AdmittedNativeSession>,
    }

    impl ProofIo for RetainedProof {
        fn prove(
            &mut self,
            _endpoint: &NativeEndpointIdentity,
            host_public_key: &[u8],
            expected_marker: &[u8],
            _timeout: Duration,
        ) -> Result<NativeSshProof> {
            Ok(NativeSshProof {
                marker_sha256: sha256(expected_marker),
                host_key_sha256: sha256(host_public_key),
                mounts: vec![["/dev/md0".into(), "/".into(), "hfs".into()]],
            })
        }

        fn take_admitted_session(&mut self) -> Option<AdmittedNativeSession> {
            self.admitted.take()
        }
    }

    struct AcceptPinned;

    impl SshRunner for AcceptPinned {
        fn run(
            &mut self,
            _argv: &[OsString],
            _interactive: bool,
            _timeout: Duration,
        ) -> std::io::Result<SshCommandOutcome> {
            Ok(SshCommandOutcome::Success)
        }

        fn open_master(
            &mut self,
            _argv: &[OsString],
            _ready: &[OsString],
            _timeout: Duration,
        ) -> std::io::Result<SshCommandOutcome> {
            Ok(SshCommandOutcome::Success)
        }
    }

    fn admitted_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, AdmittedNativeSession) {
        let directory = tempfile::tempdir().unwrap();
        let records = directory.path().join("records");
        fs::create_dir(&records).unwrap();
        fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
        let orchard = directory.path().join("orchard");
        fs::write(&orchard, b"program").unwrap();
        fs::set_permissions(&orchard, fs::Permissions::from_mode(0o700)).unwrap();
        let identity = directory.path().join("identity");
        fs::write(&identity, b"private identity").unwrap();
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o600)).unwrap();
        let host_key = normalized_host_key(host_public_line(7).as_bytes()).unwrap();
        let transport = SshTransport::native_recovery(
            &records,
            0xaaaabbbbccc,
            "12345678-1234-4abc-8def-123456789abc",
            RecoveryEndpoint::UsbMux {
                udid: endpoint().udid,
            },
            &orchard,
            &identity,
            &host_key,
        )
        .unwrap();
        let config = transport.config.clone();
        let known_hosts = transport.known_hosts.clone();
        let admitted = transport
            .admit_pinned_session_with(Duration::from_secs(2), &mut AcceptPinned)
            .unwrap();
        (
            directory,
            config,
            known_hosts,
            AdmittedNativeSession {
                transport: admitted,
            },
        )
    }

    fn fixed_time() -> Result<i64> {
        Ok(1_796_000_000)
    }

    #[test]
    fn native_adapter_rejects_a_swapped_endpoint_before_keyed_ssh() {
        let calls = Rc::new(Cell::new(0));
        let mut native = Native::with_parts(
            Box::new(FakeDiscovery {
                lists: VecDeque::new(),
            }),
            Box::new(FakeProof {
                calls: calls.clone(),
            }),
            endpoint(),
            fixed_time,
        );
        assert_eq!(native.unix_time().unwrap(), 1_796_000_000);
        let mut changed = endpoint();
        changed.location = "0x2220000".into();
        assert_eq!(
            native
                .keyed_ssh_proof(
                    &changed,
                    b"ssh-ed25519 key comment\n",
                    b"marker",
                    Duration::from_secs(1),
                )
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn native_adapter_attempts_one_keyed_proof_and_never_reopens_it() {
        let calls = Rc::new(Cell::new(0));
        let mut native = Native::with_parts(
            Box::new(FakeDiscovery {
                lists: VecDeque::new(),
            }),
            Box::new(FakeProof {
                calls: calls.clone(),
            }),
            endpoint(),
            fixed_time,
        );
        let host = host_public_line(7);
        let proof = native
            .keyed_ssh_proof(
                &endpoint(),
                host.as_bytes(),
                b"marker",
                Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(proof.marker_sha256, sha256(b"marker"));
        assert_eq!(calls.get(), 1);
        assert_eq!(
            native
                .keyed_ssh_proof(
                    &endpoint(),
                    host.as_bytes(),
                    b"marker",
                    Duration::from_secs(1),
                )
                .unwrap_err()
                .code,
            Code::Refused
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(
            native.take_admitted_session().unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn taken_native_session_retains_exact_ssh_records() {
        for replace_known_hosts in [false, true] {
            let (_directory, config, known_hosts, admitted) = admitted_fixture();
            let mut native = Native::with_parts(
                Box::new(FakeDiscovery {
                    lists: VecDeque::new(),
                }),
                Box::new(RetainedProof {
                    admitted: Some(admitted),
                }),
                endpoint(),
                fixed_time,
            );
            let host = host_public_line(7);
            native
                .keyed_ssh_proof(
                    &endpoint(),
                    host.as_bytes(),
                    b"marker",
                    Duration::from_secs(1),
                )
                .unwrap();
            let admitted = native.take_admitted_session().unwrap();
            let path = if replace_known_hosts {
                known_hosts
            } else {
                config
            };
            let replacement = path.with_extension("replacement");
            let bytes = fs::read(&path).unwrap();
            fs::write(&replacement, vec![b'x'; bytes.len()]).unwrap();
            fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
            fs::rename(replacement, path).unwrap();
            assert_eq!(
                admitted
                    .transport()
                    .with_transport(|_| Ok(()))
                    .unwrap_err()
                    .code,
                Code::DeviceChanged
            );
        }
    }

    #[test]
    fn marker_host_key_and_mount_proof_parsing_is_strict() {
        let blob = ed25519_blob(7);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
        let host = host_public_line(7);
        assert_eq!(host.len(), 106);
        assert_eq!(
            normalized_host_key(host.as_bytes()).unwrap(),
            format!("ssh-ed25519 {encoded}")
        );
        assert_eq!(
            host_key_blob_sha256(host.as_bytes()).unwrap(),
            sha256(&blob)
        );
        assert_eq!(
            parse_mounts(b"/dev/md0 on / (hfs, local, read-only)\ndevfs on /dev (devfs, local)\n")
                .unwrap(),
            vec![
                [
                    String::from("/dev/md0"),
                    String::from("/"),
                    String::from("hfs"),
                ],
                [
                    String::from("devfs"),
                    String::from("/dev"),
                    String::from("devfs"),
                ],
            ]
        );
        assert!(parse_mounts(b"/dev/md0 on / (hfs)\nother on / (hfs)\n").is_err());
        assert!(normalized_host_key(b"ssh-ed25519 bad comment\nextra\n").is_err());
    }

    fn ed25519_blob(byte: u8) -> Vec<u8> {
        let mut blob = Vec::with_capacity(51);
        blob.extend_from_slice(&11_u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&32_u32.to_be_bytes());
        blob.extend_from_slice(&[byte; 32]);
        blob
    }

    fn host_public_line(byte: u8) -> String {
        format!(
            "ssh-ed25519 {} orchard-p105-host-abcdef\n",
            base64::engine::general_purpose::STANDARD.encode(ed25519_blob(byte))
        )
    }

    #[test]
    fn process_contract_rejects_changed_endpoint_and_paths() {
        let target = TargetIdentity {
            ecid: "00000aaaabbbbccc".into(),
            location: "0x2110000".into(),
            serial_number: "F4KJQ5SNF195".into(),
        };
        let mut contract = NativeEndpoint {
            transport: "usbmux".into(),
            udid: "af73dd5a34c97619915b3befa86654b54b97b1be".into(),
            product: "Apple Mobile Device (Recovery Mode)".into(),
            port: 22,
            location_policy: "run-target".into(),
            observation_timeout_seconds: 30,
            ssh_timeout_seconds: 30,
            marker_member: "inputs/recovery-marker".into(),
            marker_path: "/private/etc/p105-recovery-build.json".into(),
            mounts_command: "/sbin/mount".into(),
            proof_clock: "host-unix-seconds".into(),
            bootx_to_keyed_endpoint_seconds_maximum: 300,
            mounts: vec![],
        };
        validate_process_inputs("12345678-1234-4abc-8def-123456789abc", &target, &contract)
            .unwrap();
        contract.port = 23;
        assert!(validate_process_inputs(
            "12345678-1234-4abc-8def-123456789abc",
            &target,
            &contract,
        )
        .is_err());
        contract.port = 22;
        contract.marker_path = "/private/etc/../secret".into();
        assert!(validate_process_inputs(
            "12345678-1234-4abc-8def-123456789abc",
            &target,
            &contract,
        )
        .is_err());
    }
}
