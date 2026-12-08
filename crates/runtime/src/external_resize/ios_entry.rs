//! Target-bound iOS admission and the one-call Linux kDFU handoff.

use super::artifact::Driver;
use super::convert::Ssh;
use super::coordinator::Session;
use super::entry::{self, CallDisposition, EntryAction, IosSessionEvidence};
use super::journal::{MemberReceipt, Operation, RunBinding};
use super::native_provider::Member;
use super::native_route;
use super::transport::{
    Admission, RemoteOutput, SshTransport, TransitionOutput, TransitionState, TransportEvidence,
    UploadReceipt,
};
use flate2::read::GzDecoder;
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::select::Selector;
use orchard_device::session::Session as DeviceSession;
use orchard_usb::{Device, Host, Mode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const IOS_UDID_BYTES: usize = 40;
const STAGE_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSITION_TIMEOUT: Duration = Duration::from_secs(60);
pub const KDFU_OBSERVE_TIMEOUT: Duration = Duration::from_secs(30);
const KDFU_MARKER: &str = "ORCHARD P105 LINUX IBSS EXEC 1";
const KLOADER_BYTES: u64 = 52_064;
const KLOADER_SHA256: &str = "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132";
const IBSS_BYTES: u64 = 77_824;
const IBSS_SHA256: &str = "e3003f7a7f42443e65aba517518941a13b0bf1a6a9f8a1af3a7570e1d4d03d21";
const IOS_IDENTITY_COMMAND: &str =
    "LC_ALL=C ioreg -p IODeviceTree -r -n chosen -k unique-chip-id -x";
const IOS_PLATFORM_COMMAND: &str = "/usr/sbin/sysctl -n hw.machine kern.osversion";
const IOS_PACKAGE_PATH: &str = ".build/ui/device/resize-hfs_0.1_iphoneos-arm.deb";
const IOS_WORKER_ARCHIVE_PATH: &str = "./usr/libexec/resize-hfs-cli";
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_IOREG_IDENTITY: usize = 64 << 10;
const MAX_PLATFORM_IDENTITY: usize = 256;
const MAX_WORKER_IDENTITY: usize = 4096;
const MAX_RECEIPT: u64 = 256 << 10;
static RECEIPT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// The standalone identity worker reauthenticated from the verified Resize
/// HFS Debian package. Its bytes remain private to this route.
#[derive(Debug)]
pub struct IosIdentityWorker {
    bytes: Vec<u8>,
    package_sha256: String,
    worker_sha256: String,
}

impl IosIdentityWorker {
    pub fn from_driver(driver: &Driver) -> Result<IosIdentityWorker> {
        let package = exact_local_file(
            &driver.root.join(IOS_PACKAGE_PATH),
            0o644,
            64 << 20,
            &driver.ios_package_sha256,
            "verified Resize HFS iOS package",
        )?;
        let data = deb_member(&package, "data.tar.gz")?;
        let mut decoder = GzDecoder::new(data);
        let mut tar = Vec::new();
        (&mut decoder)
            .take(128 << 20)
            .read_to_end(&mut tar)
            .map_err(|error| format_error(format!("cannot decompress the iOS package: {error}")))?;
        if tar.len() as u64 >= 128 << 20 {
            return Err(Error::new(
                Code::TooLarge,
                "the iOS package data archive exceeds its limit",
            ));
        }
        let archive = orchard_formats::tar::read(&tar).map_err(|error| {
            format_error(format!("the iOS package data archive is invalid: {error}"))
        })?;
        let mut workers = archive
            .files
            .iter()
            .filter(|file| file.path == IOS_WORKER_ARCHIVE_PATH);
        let worker = workers
            .next()
            .ok_or_else(|| format_error("the iOS package has no identity-bound worker"))?;
        if workers.next().is_some()
            || worker.mode != 0o700
            || worker.data.is_empty()
            || worker.data.len() > 4 << 20
            || sha256(worker.data) != driver.ios_worker_sha256
        {
            return Err(changed(
                "the identity-bound worker differs from the verified driver receipt",
            ));
        }
        Ok(IosIdentityWorker {
            bytes: worker.data.to_vec(),
            package_sha256: driver.ios_package_sha256.clone(),
            worker_sha256: driver.ios_worker_sha256.clone(),
        })
    }
}

/// An admitted password-authenticated iOS transport and its canonical
/// coordinator identity. The caller keeps this value alive while the driver
/// uses the OpenSSH control master.
pub struct AdmittedIos {
    transport: SshTransport,
    transport_pin: IosTransportPin,
    session: Session,
    proof: entry::ProvedIdentity,
    records: PathBuf,
    target: super::journal::TargetBinding,
    identity_receipt_sha256: String,
    normal: DeviceSession<Host>,
}

impl AdmittedIos {
    pub fn transport(&self) -> Result<&SshTransport> {
        self.transport_pin.validate(&self.transport)?;
        Ok(&self.transport)
    }

    pub fn session(&self) -> Result<&Session> {
        self.transport_pin.validate(&self.transport)?;
        Ok(&self.session)
    }

    pub fn identity_receipt_sha256(&self) -> &str {
        &self.identity_receipt_sha256
    }

    pub(crate) fn proof(&self) -> Result<&entry::ProvedIdentity> {
        self.transport_pin.validate(&self.transport)?;
        Ok(&self.proof)
    }

    pub(crate) fn udid(&self) -> &str {
        self.normal.device().identity.udid.as_deref().expect("admitted normal-mode UDID")
    }

    pub(crate) fn usb_location(&self) -> &str {
        &self.normal.device().location
    }

    /// Run entry work only through this target-proved transport. Keep the
    /// admitted SSH records pinned around staging and transition dispatch.
    pub(crate) fn with_transport<T>(
        &self,
        work: impl FnOnce(&SshTransport) -> Result<T>,
    ) -> Result<T> {
        self.transport_pin.validate(&self.transport)?;
        let result = work(&self.transport);
        self.transport_pin.validate(&self.transport)?;
        result
    }

    /// Retain the physical target lock while the entry code observes the
    /// submitted mode change. No new USB selection is made here.
    pub(crate) fn into_usb(self) -> DeviceSession<Host> {
        self.transport.close();
        self.normal
    }
}

/// Opens or reuses the one password-authenticated iOS transport, then binds
/// its public evidence to this operation's entry record.
pub fn admit_ios(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    driver: &Driver,
    records: &Path,
    udid: &str,
    orchard_program: &Path,
) -> Result<AdmittedIos> {
    require_ios_operation(operation)?;
    let handle = store.start(operation)?;
    let (admitted, proof) = open_admitted_ios(binding, driver, records, udid, orchard_program)?;
    store.ready(handle, proof)?;
    Ok(admitted)
}

/// Opens the same target-bound iOS route for a Linux recovery entry. The
/// Linux entry remains preparing until its kloader call and recovery identity
/// have both been proved.
pub fn admit_linux_kdfu_ios(
    binding: &RunBinding,
    driver: &Driver,
    records: &Path,
    udid: &str,
    orchard_program: &Path,
) -> Result<AdmittedIos> {
    open_admitted_ios(binding, driver, records, udid, orchard_program)
        .map(|(admitted, _proof)| admitted)
}

fn open_admitted_ios(
    binding: &RunBinding,
    driver: &Driver,
    records: &Path,
    udid: &str,
    orchard_program: &Path,
) -> Result<(AdmittedIos, entry::ProvedIdentity)> {
    let worker = IosIdentityWorker::from_driver(driver)?;
    let ecid = target_ecid(binding)?;
    let normal = lock_normal_ios(udid)?;
    let mut transport = SshTransport::ios(records, ecid, udid, orchard_program)?;
    let (session, identity_receipt_sha256, proof, transport_pin) =
        prove_admitted_ios_with(binding, udid, normal.device(), &worker, &mut transport)?;
    Ok((
        AdmittedIos {
            transport,
            transport_pin,
            session,
            proof: proof.clone(),
            records: records.to_owned(),
            target: binding.target.clone(),
            identity_receipt_sha256,
            normal,
        },
        proof,
    ))
}

fn lock_normal_ios(udid: &str) -> Result<DeviceSession<Host>> {
    require_udid(udid)?;
    let matching: Vec<_> = orchard_usb::list()
        .map_err(|error| {
            Error::new(
                Code::Usb,
                format!("list the normal-mode iOS target: {error}"),
            )
        })?
        .into_iter()
        .filter(|device| {
            device.mode == Mode::Normal && device.identity.udid.as_deref() == Some(udid)
        })
        .collect();
    let selected = match matching.as_slice() {
        [selected] => selected,
        [] => {
            return Err(Error::new(
                Code::NoDevice,
                "the selected normal-mode iOS target is not connected",
            ))
        }
        _ => {
            return Err(Error::new(
                Code::Ambiguous,
                "more than one normal-mode iOS target reports the selected UDID",
            ))
        }
    };
    let selector = Selector {
        location: Some(selected.location.clone()),
        mode: Some(Mode::Normal),
        ecid: None,
    };
    let session = DeviceSession::start(Host, &selector, None)?;
    validate_locked_normal_ios(udid, session.device())?;
    Ok(session)
}

fn validate_locked_normal_ios(udid: &str, device: &Device) -> Result<()> {
    if device.mode != Mode::Normal
        || device.system.is_some()
        || device.identity.udid.as_deref() != Some(udid)
        || device.location.is_empty()
        || device.location.len() > 128
        || !device
            .location
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(changed(
            "the locked normal-mode iOS device differs from the selected target",
        ));
    }
    Ok(())
}

trait IosAdmission {
    fn admit(&mut self) -> Result<Admission>;
    fn evidence(&self) -> Result<TransportEvidence>;
    fn alias(&self) -> &str;
    fn config(&self) -> &Path;
    fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput>;
    fn upload_exact(
        &mut self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt>;

    fn pin(&self) -> Result<IosTransportPin> {
        Ok(IosTransportPin {
            evidence: self.evidence()?,
            held: None,
        })
    }
}

impl IosAdmission for SshTransport {
    fn admit(&mut self) -> Result<Admission> {
        SshTransport::admit(self)
    }

    fn evidence(&self) -> Result<TransportEvidence> {
        SshTransport::evidence(self)
    }

    fn alias(&self) -> &str {
        &self.alias
    }

    fn config(&self) -> &Path {
        &self.config
    }

    fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
        SshTransport::command(self, command, timeout)
    }

    fn upload_exact(
        &mut self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt> {
        SshTransport::upload_exact(self, path, mode, bytes, timeout)
    }

    fn pin(&self) -> Result<IosTransportPin> {
        IosTransportPin::live(self)
    }
}

struct IosTransportPin {
    evidence: TransportEvidence,
    held: Option<HeldTransportFiles>,
}

struct HeldTransportFiles {
    config: HeldTransportFile,
    known_hosts: HeldTransportFile,
}

struct HeldTransportFile {
    path: PathBuf,
    file: File,
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
    links: u64,
    bytes: u64,
    sha256: String,
}

impl IosTransportPin {
    fn live(transport: &SshTransport) -> Result<IosTransportPin> {
        let evidence = transport.evidence()?;
        let pin = IosTransportPin {
            held: Some(HeldTransportFiles {
                config: HeldTransportFile::open(
                    &transport.config,
                    64 << 10,
                    &evidence.config_sha256,
                    "iOS SSH config",
                )?,
                known_hosts: HeldTransportFile::open(
                    &transport.known_hosts,
                    32 << 10,
                    &evidence.known_hosts_sha256,
                    "iOS SSH known-hosts",
                )?,
            }),
            evidence,
        };
        pin.validate(transport)?;
        Ok(pin)
    }

    fn validate(&self, transport: &impl IosAdmission) -> Result<()> {
        if transport.evidence()? != self.evidence || transport.alias() != self.evidence.alias {
            return Err(changed("the admitted iOS SSH evidence changed"));
        }
        if let Some(held) = &self.held {
            held.config.validate()?;
            held.known_hosts.validate()?;
        }
        Ok(())
    }
}

impl HeldTransportFile {
    fn open(path: &Path, maximum: u64, sha256: &str, name: &str) -> Result<Self> {
        require_sha(sha256, name)?;
        let file = open_no_follow(path)?;
        let metadata = file.metadata().context(path.display())?;
        let named = fs::symlink_metadata(path).context(path.display())?;
        if !named.file_type().is_file()
            || named.uid() != effective_uid()
            || named.mode() & 0o7777 != 0o600
            || named.nlink() != 1
            || named.len() == 0
            || named.len() > maximum
            || named.dev() != metadata.dev()
            || named.ino() != metadata.ino()
        {
            return Err(changed(format!("the {name} metadata changed")));
        }
        if file_sha256_at(&file, named.len(), name)? != sha256 {
            return Err(changed(format!("the {name} bytes changed")));
        }
        Ok(Self {
            path: path.to_owned(),
            file,
            dev: named.dev(),
            ino: named.ino(),
            uid: named.uid(),
            mode: named.mode(),
            links: named.nlink(),
            bytes: named.len(),
            sha256: sha256.into(),
        })
    }

    fn validate(&self) -> Result<()> {
        let opened = self.file.metadata().context(self.path.display())?;
        let named = fs::symlink_metadata(&self.path).context(self.path.display())?;
        if !named.file_type().is_file()
            || named.dev() != self.dev
            || named.ino() != self.ino
            || named.uid() != self.uid
            || named.mode() != self.mode
            || named.nlink() != self.links
            || named.len() != self.bytes
            || opened.dev() != self.dev
            || opened.ino() != self.ino
            || opened.uid() != self.uid
            || opened.mode() != self.mode
            || opened.nlink() != self.links
            || opened.len() != self.bytes
            || file_sha256_at(&self.file, self.bytes, "held iOS SSH file")? != self.sha256
        {
            return Err(changed("the held iOS SSH file changed"));
        }
        Ok(())
    }
}

fn file_sha256_at(file: &File, bytes: u64, name: &str) -> Result<String> {
    let capacity = usize::try_from(bytes)
        .map_err(|_| format_error(format!("the {name} size is not representable")))?;
    let mut content = vec![0u8; capacity];
    let mut offset = 0usize;
    while offset < content.len() {
        let count = file
            .read_at(&mut content[offset..], offset as u64)
            .context(name)?;
        if count == 0 {
            return Err(changed(format!("the {name} became shorter")));
        }
        offset += count;
    }
    Ok(sha256(&content))
}

struct PinnedIosAdmission<'a, T> {
    transport: &'a mut T,
    pin: &'a IosTransportPin,
}

impl<T: IosAdmission> IosAdmission for PinnedIosAdmission<'_, T> {
    fn admit(&mut self) -> Result<Admission> {
        Err(refused("the admitted iOS transport is already pinned"))
    }

    fn evidence(&self) -> Result<TransportEvidence> {
        self.transport.evidence()
    }

    fn alias(&self) -> &str {
        self.transport.alias()
    }

    fn config(&self) -> &Path {
        self.transport.config()
    }

    fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
        self.pin.validate(self.transport)?;
        let result = self.transport.command(command, timeout);
        self.pin.validate(self.transport)?;
        result
    }

    fn upload_exact(
        &mut self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt> {
        self.pin.validate(self.transport)?;
        let result = self.transport.upload_exact(path, mode, bytes, timeout);
        self.pin.validate(self.transport)?;
        result
    }
}

#[cfg(test)]
fn admit_ios_with(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    udid: &str,
    normal: &Device,
    worker: &IosIdentityWorker,
    transport: &mut impl IosAdmission,
) -> Result<(Session, String)> {
    require_ios_operation(operation)?;
    let handle = store.start(operation)?;
    let (session, identity_receipt_sha256, proof, _pin) =
        prove_admitted_ios_with(binding, udid, normal, worker, transport)?;
    store.ready(handle, proof)?;
    Ok((session, identity_receipt_sha256))
}

fn prove_admitted_ios_with(
    binding: &RunBinding,
    udid: &str,
    normal: &Device,
    worker: &IosIdentityWorker,
    transport: &mut impl IosAdmission,
) -> Result<(Session, String, entry::ProvedIdentity, IosTransportPin)> {
    target_ecid(binding)?;
    require_udid(udid)?;
    validate_locked_normal_ios(udid, normal)?;
    transport.admit()?;
    let pin = transport.pin()?;
    let evidence = pin.evidence.clone();
    if evidence.alias != transport.alias() {
        return Err(changed("the admitted iOS SSH alias changed"));
    }
    let identity_receipt_sha256 = prove_ios_target(
        binding,
        udid,
        &normal.location,
        worker,
        &mut PinnedIosAdmission {
            transport,
            pin: &pin,
        },
    )?;
    pin.validate(transport)?;
    let proof = entry::ios_identity(
        binding,
        &IosSessionEvidence {
            udid: udid.into(),
            ecid: binding.target.ecid.clone(),
            hardware_model: binding.target.hardware_model.clone(),
            product: binding.target.product.clone(),
            ios_build: binding.target.ios_build.clone(),
            identity_source: "IODeviceTree:/chosen".into(),
            usb_location: normal.location.clone(),
            identity_receipt_sha256: identity_receipt_sha256.clone(),
            provider_worker_sha256: worker.worker_sha256.clone(),
            alias: evidence.alias,
            ssh_config_sha256: evidence.config_sha256,
            known_hosts_sha256: evidence.known_hosts_sha256,
            host_key_blob_sha256: evidence.host_key_blob_sha256,
        },
    )?;
    let identity = proof.binding().clone();
    Ok((
        Session {
            ssh: Ssh {
                alias: transport.alias().into(),
                config: transport.config().to_owned(),
            },
            identity,
        },
        identity_receipt_sha256,
        proof,
        pin,
    ))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoundIosIdentity {
    schema_version: u32,
    scope: String,
    product_type: String,
    build_version: String,
    ecid: String,
}

fn prove_ios_target(
    binding: &RunBinding,
    udid: &str,
    usb_location: &str,
    worker: &IosIdentityWorker,
    transport: &mut impl IosAdmission,
) -> Result<String> {
    let ecid = target_ecid(binding)?;
    let ioreg = exact_remote_output(
        transport.command(IOS_IDENTITY_COMMAND, IDENTITY_TIMEOUT)?,
        MAX_IOREG_IDENTITY,
        "iOS IODeviceTree identity",
    )?;
    let observed_ecid = parse_ioreg_ecid(&ioreg)?;
    if observed_ecid != ecid {
        return Err(changed(
            "the live iOS ECID differs from the retained target",
        ));
    }
    let platform = exact_remote_output(
        transport.command(IOS_PLATFORM_COMMAND, IDENTITY_TIMEOUT)?,
        MAX_PLATFORM_IDENTITY,
        "iOS product and build identity",
    )?;
    let expected_platform = format!("{}\n{}\n", binding.target.product, binding.target.ios_build);
    if platform != expected_platform.as_bytes() {
        return Err(changed(
            "the live iOS product or build differs from the retained target",
        ));
    }
    require_sha(&worker.package_sha256, "iOS package receipt")?;
    require_sha(&worker.worker_sha256, "iOS identity worker receipt")?;
    if sha256(&worker.bytes) != worker.worker_sha256 {
        return Err(changed("the retained iOS identity worker bytes changed"));
    }
    let suffix = run_suffix(&binding.run_id, "iOS identity")?;
    let remote_stage = format!("/private/var/root/orchard-p105-identity-{suffix}");
    let remote_worker = format!("{remote_stage}/resize-hfs-cli");
    let stage = identity_stage_request(
        &remote_stage,
        &remote_worker,
        worker.bytes.len() as u64,
        &worker.worker_sha256,
    );
    let stage_state = exact_remote_output(
        transport.command(&stage.prepare, IDENTITY_TIMEOUT)?,
        16,
        "provider identity-bound stage",
    )?;
    let expected_upload_state = match stage_state.as_slice() {
        b"empty\n" => super::transport::UploadState::Created,
        b"reused\n" => super::transport::UploadState::Reused,
        _ => {
            return Err(refused(
                "the provider identity-bound stage returned another state",
            ))
        }
    };
    let worker_upload =
        transport.upload_exact(&remote_worker, 0o700, &worker.bytes, UPLOAD_TIMEOUT)?;
    if worker_upload.path != remote_worker
        || worker_upload.bytes != worker.bytes.len() as u64
        || worker_upload.mode != 0o700
        || worker_upload.sha256 != worker.worker_sha256
        || worker_upload.state != expected_upload_state
    {
        return Err(changed(
            "the provider identity-bound upload receipt changed",
        ));
    }
    let identity_command = format!("{} {ecid:x}", stage.execute);
    let bound_output = exact_remote_output(
        transport.command(&identity_command, IDENTITY_TIMEOUT)?,
        MAX_WORKER_IDENTITY,
        "provider identity-bound result",
    )?;
    let bound: BoundIosIdentity = serde_json::from_slice(&bound_output).map_err(|error| {
        format_error(format!(
            "the provider identity-bound result is invalid: {error}"
        ))
    })?;
    if bound.schema_version != 1
        || bound.scope != "device_identity"
        || bound.product_type != binding.target.product
        || bound.build_version != binding.target.ios_build
        || bound.ecid != binding.target.ecid
    {
        return Err(changed(
            "the provider identity-bound result differs from the retained target",
        ));
    }
    entry::digest_value(&json!({
        "hardware_model": binding.target.hardware_model,
        "identity_bound": bound,
        "identity_bound_command": "identity-bound",
        "identity_bound_output_sha256": sha256(&bound_output),
        "ioreg_output_sha256": sha256(&ioreg),
        "kind": "orchard.external-resize-ios-live-identity.v1",
        "platform_output_sha256": sha256(&platform),
        "schema": 1,
        "target": binding.target,
        "udid": udid,
        "usb_location": usb_location,
        "package_sha256": worker.package_sha256,
        "worker_receipt": {
            "bytes": worker_upload.bytes,
            "mode": worker_upload.mode,
            "path": worker_upload.path,
            "sha256": worker_upload.sha256,
        },
        "worker_sha256": worker.worker_sha256,
    }))
}

struct IdentityStageRequest {
    prepare: String,
    execute: String,
}

fn identity_stage_request(
    remote_stage: &str,
    remote_worker: &str,
    worker_bytes: u64,
    worker_sha256: &str,
) -> IdentityStageRequest {
    let directory_check = format!(
        "test ! -L {remote_stage}; test -d {remote_stage}; test \"$(/usr/bin/stat -f '%u %Lp %l' {remote_stage})\" = '0 700 2'"
    );
    let inventory = format!(
        "for p in {remote_stage}/* {remote_stage}/.[!.]* {remote_stage}/..?*; do if [ -e \"$p\" ] || [ -L \"$p\" ]; then test \"$p\" = {remote_worker} || exit 70; fi; done"
    );
    let digest = remote_digest_check(remote_worker, worker_sha256);
    let worker_check = format!(
        "test ! -L {remote_worker}; test -f {remote_worker}; test \"$(/usr/bin/stat -f '%u %Lp %l %z' {remote_worker})\" = '0 700 1 {worker_bytes}'; {digest}"
    );
    let prepare = format!(
        "set -eu; if [ ! -e {remote_stage} ] && [ ! -L {remote_stage} ]; then umask 077; /bin/mkdir {remote_stage}; fi; {directory_check}; seen=0; for p in {remote_stage}/* {remote_stage}/.[!.]* {remote_stage}/..?*; do if [ -e \"$p\" ] || [ -L \"$p\" ]; then test \"$p\" = {remote_worker} || exit 70; seen=1; fi; done; if [ \"$seen\" = 0 ]; then printf 'empty\\n'; else {worker_check}; printf 'reused\\n'; fi"
    );
    let execute = format!(
        "set -eu; {directory_check}; {inventory}; {worker_check}; exec {remote_worker} identity-bound"
    );
    IdentityStageRequest { prepare, execute }
}

fn exact_local_file(
    path: &Path,
    mode: u32,
    limit: u64,
    expected_sha256: &str,
    name: &str,
) -> Result<Vec<u8>> {
    require_sha(expected_sha256, name)?;
    let named = fs::symlink_metadata(path).context(path.display())?;
    if !named.file_type().is_file()
        || named.uid() != effective_uid()
        || named.mode() & 0o7777 != mode
        || named.nlink() != 1
        || named.len() == 0
        || named.len() > limit
    {
        return Err(changed(format!("the {name} metadata changed")));
    }
    let mut file = open_no_follow(path)?;
    let opened = file.metadata().context(path.display())?;
    if opened.dev() != named.dev() || opened.ino() != named.ino() {
        return Err(changed(format!("the {name} changed while opening")));
    }
    let mut bytes = Vec::with_capacity(named.len() as usize);
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    let after = fs::symlink_metadata(path).context(path.display())?;
    let opened_after = file.metadata().context(path.display())?;
    if after.dev() != opened.dev()
        || after.ino() != opened.ino()
        || opened_after.dev() != opened.dev()
        || opened_after.ino() != opened.ino()
        || bytes.len() as u64 != named.len()
        || sha256(&bytes) != expected_sha256
    {
        return Err(changed(format!("the {name} bytes changed")));
    }
    Ok(bytes)
}

fn deb_member<'a>(deb: &'a [u8], wanted: &str) -> Result<&'a [u8]> {
    if !deb.starts_with(b"!<arch>\n") {
        return Err(format_error("the iOS package is not a Debian ar archive"));
    }
    let mut at = 8usize;
    let mut debian_binary = None;
    let mut control = None;
    let mut data = None;
    while at < deb.len() {
        let header = deb
            .get(at..at + 60)
            .ok_or_else(|| format_error("the iOS package has a truncated ar header"))?;
        if &header[58..60] != b"`\n" {
            return Err(format_error("the iOS package has an invalid ar header"));
        }
        let raw_name = std::str::from_utf8(&header[..16])
            .map_err(|_| format_error("the iOS package has a non-UTF-8 ar name"))?;
        let name = raw_name.trim().trim_end_matches('/');
        let size_text = std::str::from_utf8(&header[48..58])
            .map_err(|_| format_error("the iOS package has an invalid ar size"))?;
        let size = size_text
            .trim()
            .parse::<usize>()
            .map_err(|_| format_error("the iOS package has an invalid ar size"))?;
        let start = at + 60;
        let bytes = deb
            .get(start..start + size)
            .ok_or_else(|| format_error("the iOS package has a truncated ar member"))?;
        let slot = match name {
            "debian-binary" => &mut debian_binary,
            "control.tar.gz" => &mut control,
            "data.tar.gz" => &mut data,
            _ => return Err(format_error("the iOS package has an unexpected ar member")),
        };
        if slot.replace(bytes).is_some() {
            return Err(format_error("the iOS package repeats an ar member"));
        }
        at = start
            .checked_add(size + (size & 1))
            .ok_or_else(|| format_error("the iOS package ar size overflowed"))?;
    }
    if at != deb.len()
        || debian_binary != Some(b"2.0\n".as_slice())
        || control.is_none()
        || data.is_none()
    {
        return Err(format_error("the iOS package ar inventory is incomplete"));
    }
    match wanted {
        "data.tar.gz" => Ok(data.expect("validated data member")),
        _ => Err(format_error(
            "the requested iOS package member is unsupported",
        )),
    }
}

fn exact_remote_output(output: RemoteOutput, limit: usize, name: &str) -> Result<Vec<u8>> {
    if !output.stderr.is_empty() {
        return Err(refused(format!("the {name} wrote a diagnostic")));
    }
    if output.stdout.is_empty() || output.stdout.len() > limit {
        return Err(format_error(format!("the {name} has an invalid size")));
    }
    Ok(output.stdout)
}

fn parse_ioreg_ecid(raw: &[u8]) -> Result<u64> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| format_error("the iOS IODeviceTree identity is not UTF-8"))?;
    let matching: Vec<_> = text
        .lines()
        .filter(|line| line.contains("\"unique-chip-id\""))
        .collect();
    if matching.len() != 1 {
        return Err(format_error(
            "the iOS IODeviceTree identity does not name one ECID",
        ));
    }
    let line = matching[0].trim_matches(|character| matches!(character, ' ' | '\t' | '|'));
    let (name, value) = line
        .split_once('=')
        .ok_or_else(|| format_error("the iOS IODeviceTree ECID line is malformed"))?;
    if name.trim() != "\"unique-chip-id\"" {
        return Err(format_error("the iOS IODeviceTree ECID name is malformed"));
    }
    let value = value.trim();
    let hex = value
        .strip_prefix('<')
        .and_then(|value| value.strip_suffix('>'))
        .ok_or_else(|| format_error("the iOS IODeviceTree ECID value is malformed"))?;
    if hex.len() != 16 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format_error(
            "the iOS IODeviceTree ECID bytes are malformed",
        ));
    }
    let mut little = [0u8; 8];
    for (index, byte) in little.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16)
            .map_err(|_| format_error("the iOS IODeviceTree ECID bytes are malformed"))?;
    }
    Ok(u64::from_le_bytes(little))
}

/// Exact kDFU identity accepted after the one-shot iOS kloader command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KdfuObservation {
    pub location: String,
    pub product: String,
    pub chip_id: String,
    pub board_id: String,
    pub ecid: String,
}

/// The caller retains the locked USB session returned by its observer.
#[derive(Debug)]
pub struct KdfuReady<S> {
    pub session: S,
    pub observation: KdfuObservation,
    pub evidence_sha256: String,
}

/// One USB session which keeps the observed target locked while later route
/// code consumes it.
trait LockedKdfuSession {
    fn locked_device(&self) -> &Device;
}

impl<D: orchard_usb::Discovery> LockedKdfuSession for orchard_device::session::Session<D> {
    fn locked_device(&self) -> &Device {
        self.device()
    }
}

/// Stages the authenticated materialized iBSS on the admitted iOS endpoint,
/// invokes kloader once, and accepts success only after the caller observes
/// the exact unmarked P105 kDFU identity within the bounded window.
pub fn enter_linux_kdfu(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    prepared: &native_route::Prepared,
    admitted: AdmittedIos,
) -> Result<KdfuReady<DeviceSession<Host>>> {
    let AdmittedIos {
        transport,
        transport_pin,
        session: _,
        proof: _,
        records,
        target,
        identity_receipt_sha256,
        normal,
    } = admitted;
    if target != binding.target {
        return Err(changed(
            "the admitted iOS route belongs to another resize target",
        ));
    }
    require_sha(&identity_receipt_sha256, "admitted iOS identity receipt")?;
    let materialization = &prepared.materialization.materialization;
    let material = KdfuMaterial {
        root: materialization.root.clone(),
        kloader: materialization.inputs.ios_kloader.clone(),
        ibss: materialization.inputs.ibss_raw.clone(),
    };
    transport_pin.validate(&transport)?;
    let mut transport = LiveKdfuTransport {
        transport: &transport,
        pin: &transport_pin,
    };
    enter_linux_kdfu_with(
        store,
        binding,
        operation,
        &identity_receipt_sha256,
        &records,
        &material,
        QualifiedPins,
        &mut transport,
        |timeout| {
            let mut normal = normal;
            normal.wait_for(Mode::Dfu, timeout)?;
            Ok(normal)
        },
        |_| {},
    )
}

/// Reopens a completed Linux kDFU transition when the host stopped after the
/// target observation became durable. The device is locked directly in DFU;
/// this path has no iOS transport and cannot submit kloader again.
pub fn resume_linux_kdfu(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    prepared: &native_route::Prepared,
    records: &Path,
) -> Result<KdfuReady<DeviceSession<Host>>> {
    let materialization = &prepared.materialization.materialization;
    let material = KdfuMaterial {
        root: materialization.root.clone(),
        kloader: materialization.inputs.ios_kloader.clone(),
        ibss: materialization.inputs.ibss_raw.clone(),
    };
    resume_linux_kdfu_with(
        store,
        binding,
        operation,
        records,
        &material,
        QualifiedPins,
        |observation| {
            let selector = Selector {
                location: Some(observation.location.clone()),
                mode: Some(Mode::Dfu),
                ecid: None,
            };
            DeviceSession::start(Host, &selector, None)
        },
    )
}

fn resume_linux_kdfu_with<S>(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    records: &Path,
    material: &KdfuMaterial,
    pins: impl KdfuPins,
    observe: impl FnOnce(&KdfuObservation) -> Result<S>,
) -> Result<KdfuReady<S>>
where
    S: LockedKdfuSession,
{
    require_linux_operation(operation)?;
    let target_ecid = target_ecid(binding)?;
    let retained = open_success_receipt_for_resume(records, operation)?;
    let request = linux_kdfu_request(
        binding,
        operation,
        &retained.ios_identity_receipt_sha256,
        material,
        &pins,
    )?;
    exact_materialized_member(
        material,
        &material.kloader,
        &binding.routes.native.inputs.ios_kloader,
        pins.kloader(),
        "materialized iOS kloader",
    )?;
    exact_materialized_member(
        material,
        &material.ibss,
        &binding.routes.native.inputs.ibss_raw,
        pins.ibss(),
        "materialized raw iBSS",
    )?;
    let receipt = open_success_receipt(
        records,
        operation,
        &retained.ios_identity_receipt_sha256,
        &request.sha256,
    )?;
    validate_success_receipt(&receipt, &request, target_ecid)?;
    let handle = store.start(operation)?;
    match store.begin_call(handle, EntryAction::KloaderIbss, &request.sha256)? {
        CallDisposition::AlreadyObserved { evidence_sha256 }
            if evidence_sha256 == receipt.receipt_sha256 => {}
        CallDisposition::InspectionRequired => store.observe_interrupted_linux_kdfu(
            handle,
            &request.sha256,
            &receipt.receipt_sha256,
        )?,
        CallDisposition::AlreadyObserved { .. } => {
            return Err(changed(
                "the durable Linux kDFU receipt differs from the entry ledger",
            ))
        }
        CallDisposition::Dispatch => {
            return Err(refused(
                "the Linux kDFU transition has no durable target observation",
            ))
        }
    }
    let session = observe(&receipt.observation)?;
    let observation = validate_kdfu_device(target_ecid, session.locked_device())?;
    if observation != receipt.observation {
        return Err(changed(
            "the reopened kDFU identity differs from its durable observation",
        ));
    }
    Ok(KdfuReady {
        session,
        observation,
        evidence_sha256: receipt.receipt_sha256,
    })
}

#[derive(Debug, Clone)]
struct KdfuMaterial {
    root: PathBuf,
    kloader: Member,
    ibss: Member,
}

trait KdfuPins {
    fn kloader(&self) -> (u64, &str);
    fn ibss(&self) -> (u64, &str);
}

struct QualifiedPins;

impl KdfuPins for QualifiedPins {
    fn kloader(&self) -> (u64, &str) {
        (KLOADER_BYTES, KLOADER_SHA256)
    }

    fn ibss(&self) -> (u64, &str) {
        (IBSS_BYTES, IBSS_SHA256)
    }
}

trait KdfuTransport {
    fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput>;
    fn upload_exact(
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

struct LiveKdfuTransport<'a> {
    transport: &'a SshTransport,
    pin: &'a IosTransportPin,
}

impl KdfuTransport for LiveKdfuTransport<'_> {
    fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
        self.pin.validate(self.transport)?;
        let result = self.transport.command(command, timeout);
        self.pin.validate(self.transport)?;
        result
    }

    fn upload_exact(
        &mut self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt> {
        self.pin.validate(self.transport)?;
        let result = self.transport.upload_exact(path, mode, bytes, timeout);
        self.pin.validate(self.transport)?;
        result
    }

    fn transition(
        &mut self,
        command: &str,
        marker: &str,
        timeout: Duration,
    ) -> Result<TransitionOutput> {
        self.pin.validate(self.transport)?;
        let result = self.transport.transition(command, marker, timeout);
        self.pin.validate(self.transport)?;
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum KdfuBoundary {
    IntentPersisted,
    StageCreated,
    KloaderUploaded,
    KloaderInventoryVerified,
    IbssUploaded,
    CompleteInventoryVerified,
    TransitionArmed,
    TransitionSubmitted,
    TargetObserved,
    ReceiptPersisted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuUploadEvidence {
    path: String,
    bytes: u64,
    mode: u32,
    sha256: String,
    state: String,
}

impl From<&UploadReceipt> for KdfuUploadEvidence {
    fn from(receipt: &UploadReceipt) -> KdfuUploadEvidence {
        KdfuUploadEvidence {
            path: receipt.path.clone(),
            bytes: receipt.bytes,
            mode: receipt.mode,
            sha256: receipt.sha256.clone(),
            state: match receipt.state {
                super::transport::UploadState::Created => "created",
                super::transport::UploadState::Reused => "reused",
            }
            .into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuTransitionEvidence {
    state: String,
    dispatched: bool,
    marker_observed: bool,
    stdout_sha256: String,
    stderr_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuObservedDevice {
    mode: String,
    system: Option<String>,
    location: String,
    product: Option<String>,
    chip_id: Option<String>,
    board_id: Option<String>,
    ecid: Option<String>,
    pwned: Option<String>,
}

impl From<&TransitionOutput> for KdfuTransitionEvidence {
    fn from(transition: &TransitionOutput) -> KdfuTransitionEvidence {
        KdfuTransitionEvidence {
            state: transition_state(transition.state).into(),
            dispatched: transition.dispatched,
            marker_observed: transition
                .stdout
                .split(|byte| *byte == b'\n')
                .any(|line| line == KDFU_MARKER.as_bytes()),
            stdout_sha256: sha256(&transition.stdout),
            stderr_sha256: sha256(&transition.stderr),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuSuccessReceipt {
    kind: String,
    schema: u32,
    operation: Operation,
    ios_identity_receipt_sha256: String,
    request_sha256: String,
    last_completed_boundary: KdfuBoundary,
    kloader_upload: KdfuUploadEvidence,
    ibss_upload: KdfuUploadEvidence,
    transition: KdfuTransitionEvidence,
    observation: KdfuObservation,
    receipt_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuInspectionReceipt {
    kind: String,
    schema: u32,
    operation: Operation,
    ios_identity_receipt_sha256: String,
    request_sha256: String,
    last_completed_boundary: KdfuBoundary,
    kloader_upload: Option<KdfuUploadEvidence>,
    ibss_upload: Option<KdfuUploadEvidence>,
    transition: Option<KdfuTransitionEvidence>,
    observation: Option<KdfuObservation>,
    observed_device: Option<KdfuObservedDevice>,
    error_code: String,
    error_message_sha256: String,
    receipt_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuProgressReceipt {
    kind: String,
    schema: u32,
    operation: Operation,
    ios_identity_receipt_sha256: String,
    request_sha256: String,
    completed_boundary: KdfuBoundary,
    previous_receipt_sha256: Option<String>,
    kloader_upload: Option<KdfuUploadEvidence>,
    ibss_upload: Option<KdfuUploadEvidence>,
    receipt_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KdfuProgressAnchor {
    kind: String,
    schema: u32,
    operation: Operation,
    ios_identity_receipt_sha256: String,
    request_sha256: String,
    completed_boundary: KdfuBoundary,
    progress_receipt_sha256: String,
    previous_anchor_sha256: Option<String>,
    receipt_sha256: String,
}

struct KdfuTrace {
    boundary: KdfuBoundary,
    kloader_upload: Option<KdfuUploadEvidence>,
    ibss_upload: Option<KdfuUploadEvidence>,
    transition: Option<KdfuTransitionEvidence>,
    observation: Option<KdfuObservation>,
    observed_device: Option<KdfuObservedDevice>,
}

impl KdfuTrace {
    fn intent() -> KdfuTrace {
        KdfuTrace {
            boundary: KdfuBoundary::IntentPersisted,
            kloader_upload: None,
            ibss_upload: None,
            transition: None,
            observation: None,
            observed_device: None,
        }
    }
}

const KDFU_PROGRESS_BOUNDARIES: &[KdfuBoundary] = &[
    KdfuBoundary::IntentPersisted,
    KdfuBoundary::StageCreated,
    KdfuBoundary::KloaderUploaded,
    KdfuBoundary::KloaderInventoryVerified,
    KdfuBoundary::IbssUploaded,
    KdfuBoundary::CompleteInventoryVerified,
    KdfuBoundary::TransitionArmed,
];

struct KdfuProgress {
    trace: KdfuTrace,
    receipt_sha256: String,
}

#[allow(clippy::too_many_arguments)]
fn enter_linux_kdfu_with<S>(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    records: &Path,
    material: &KdfuMaterial,
    pins: impl KdfuPins,
    transport: &mut impl KdfuTransport,
    observe: impl FnOnce(Duration) -> Result<S>,
    before_observe_call: impl FnOnce(&mut entry::Store),
) -> Result<KdfuReady<S>>
where
    S: LockedKdfuSession,
{
    require_linux_operation(operation)?;
    let target_ecid = target_ecid(binding)?;
    let request = linux_kdfu_request(
        binding,
        operation,
        ios_identity_receipt_sha256,
        material,
        &pins,
    )?;
    let kloader = exact_materialized_member(
        material,
        &material.kloader,
        &binding.routes.native.inputs.ios_kloader,
        pins.kloader(),
        "materialized iOS kloader",
    )?;
    let ibss = exact_materialized_member(
        material,
        &material.ibss,
        &binding.routes.native.inputs.ibss_raw,
        pins.ibss(),
        "materialized raw iBSS",
    )?;
    let handle = store.start(operation)?;
    let disposition = store.begin_call(handle, EntryAction::KloaderIbss, &request.sha256)?;
    match disposition {
        CallDisposition::AlreadyObserved { evidence_sha256 } => {
            let receipt = match open_success_receipt(
                records,
                operation,
                ios_identity_receipt_sha256,
                &request.sha256,
            ) {
                Ok(receipt) => receipt,
                Err(error) => {
                    let trace = KdfuTrace {
                        boundary: KdfuBoundary::ReceiptPersisted,
                        kloader_upload: None,
                        ibss_upload: None,
                        transition: None,
                        observation: None,
                        observed_device: None,
                    };
                    return block_after_dispatch(
                        store,
                        handle,
                        records,
                        operation,
                        ios_identity_receipt_sha256,
                        &request.sha256,
                        &trace,
                        error,
                    );
                }
            };
            validate_success_receipt(&receipt, &request, target_ecid)?;
            if receipt.receipt_sha256 != evidence_sha256 {
                let trace = KdfuTrace {
                    boundary: KdfuBoundary::ReceiptPersisted,
                    kloader_upload: Some(receipt.kloader_upload.clone()),
                    ibss_upload: Some(receipt.ibss_upload.clone()),
                    transition: Some(receipt.transition.clone()),
                    observation: Some(receipt.observation.clone()),
                    observed_device: None,
                };
                return block_after_dispatch(
                    store,
                    handle,
                    records,
                    operation,
                    ios_identity_receipt_sha256,
                    &request.sha256,
                    &trace,
                    changed("the durable Linux kDFU receipt differs from the entry ledger"),
                );
            }
            let mut observed_device = None;
            let resumed = observe(KDFU_OBSERVE_TIMEOUT).and_then(|session| {
                observed_device = Some(kdfu_observed_device(session.locked_device()));
                let observation = validate_kdfu_device(target_ecid, session.locked_device())?;
                if observation != receipt.observation {
                    return Err(changed(
                        "the reopened kDFU identity differs from its durable observation",
                    ));
                }
                Ok((session, observation))
            });
            return match resumed {
                Ok((session, observation)) => Ok(KdfuReady {
                    session,
                    observation,
                    evidence_sha256,
                }),
                Err(error) => {
                    let trace = KdfuTrace {
                        boundary: KdfuBoundary::ReceiptPersisted,
                        kloader_upload: Some(receipt.kloader_upload),
                        ibss_upload: Some(receipt.ibss_upload),
                        transition: Some(receipt.transition),
                        observation: None,
                        observed_device,
                    };
                    block_after_dispatch(
                        store,
                        handle,
                        records,
                        operation,
                        ios_identity_receipt_sha256,
                        &request.sha256,
                        &trace,
                        error,
                    )
                }
            };
        }
        CallDisposition::InspectionRequired | CallDisposition::Dispatch => {}
    }

    let mut progress =
        open_progress_chain(records, operation, ios_identity_receipt_sha256, &request)?;
    if disposition == CallDisposition::InspectionRequired {
        if receipt_exists(records, &success_receipt_name(operation))? {
            let receipt = open_success_receipt(
                records,
                operation,
                ios_identity_receipt_sha256,
                &request.sha256,
            )?;
            validate_success_receipt(&receipt, &request, target_ecid)?;
            store.observe_interrupted_linux_kdfu(
                handle,
                &request.sha256,
                &receipt.receipt_sha256,
            )?;
            let mut observed_device = None;
            let resumed = observe(KDFU_OBSERVE_TIMEOUT).and_then(|session| {
                observed_device = Some(kdfu_observed_device(session.locked_device()));
                let observation = validate_kdfu_device(target_ecid, session.locked_device())?;
                if observation != receipt.observation {
                    return Err(changed(
                        "the reopened kDFU identity differs from its durable observation",
                    ));
                }
                Ok((session, observation))
            });
            return match resumed {
                Ok((session, observation)) => Ok(KdfuReady {
                    session,
                    observation,
                    evidence_sha256: receipt.receipt_sha256,
                }),
                Err(error) => {
                    let trace = KdfuTrace {
                        boundary: KdfuBoundary::ReceiptPersisted,
                        kloader_upload: Some(receipt.kloader_upload),
                        ibss_upload: Some(receipt.ibss_upload),
                        transition: Some(receipt.transition),
                        observation: None,
                        observed_device,
                    };
                    block_after_dispatch(
                        store,
                        handle,
                        records,
                        operation,
                        ios_identity_receipt_sha256,
                        &request.sha256,
                        &trace,
                        error,
                    )
                }
            };
        }
        let Some(retained) = &progress else {
            let trace = KdfuTrace::intent();
            return block_after_dispatch(
                store,
                handle,
                records,
                operation,
                ios_identity_receipt_sha256,
                &request.sha256,
                &trace,
                refused("the interrupted Linux kDFU call has no progress receipt"),
            );
        };
        if retained.trace.boundary >= KdfuBoundary::TransitionArmed {
            return block_after_dispatch(
                store,
                handle,
                records,
                operation,
                ios_identity_receipt_sha256,
                &request.sha256,
                &retained.trace,
                refused("the interrupted Linux kDFU transition may have been submitted"),
            );
        }
        store.resume_interrupted_linux_kdfu(handle, &request.sha256)?;
    } else if progress.is_some() {
        let trace = progress.as_ref().expect("checked progress");
        return block_after_dispatch(
            store,
            handle,
            records,
            operation,
            ios_identity_receipt_sha256,
            &request.sha256,
            &trace.trace,
            changed("a new Linux kDFU call has retained progress"),
        );
    }

    let mut trace = progress
        .take()
        .map(|progress| progress.trace)
        .unwrap_or_else(KdfuTrace::intent);
    let mut previous_progress_sha256 = if disposition == CallDisposition::InspectionRequired {
        open_progress_chain(records, operation, ios_identity_receipt_sha256, &request)?
            .map(|progress| progress.receipt_sha256)
    } else {
        None
    };
    let mut durable_boundary = trace.boundary;
    let result = (|| {
        if previous_progress_sha256.is_none() {
            previous_progress_sha256 = Some(persist_progress_receipt(
                records,
                operation,
                ios_identity_receipt_sha256,
                &request,
                &trace,
                None,
            )?);
        }
        let inventory = require_stage_output(
            transport.command(&request.stage_command, STAGE_TIMEOUT)?,
            "Linux kDFU stage inventory",
        )?;
        reconcile_stage_inventory(&request, &mut trace, inventory)?;
        persist_progress_through(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request,
            &mut trace,
            &mut previous_progress_sha256,
            &mut durable_boundary,
            KdfuBoundary::StageCreated,
        )?;
        if trace.kloader_upload.is_none() {
            let kloader_upload =
                transport.upload_exact(&request.remote_kloader, 0o700, &kloader, UPLOAD_TIMEOUT)?;
            trace.kloader_upload = Some((&kloader_upload).into());
        }
        persist_progress_through(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request,
            &mut trace,
            &mut previous_progress_sha256,
            &mut durable_boundary,
            KdfuBoundary::KloaderUploaded,
        )?;
        require_ready_output(
            transport.command(&request.kloader_inventory_command, STAGE_TIMEOUT)?,
            "Linux kDFU kloader inventory",
        )?;
        persist_progress_through(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request,
            &mut trace,
            &mut previous_progress_sha256,
            &mut durable_boundary,
            KdfuBoundary::KloaderInventoryVerified,
        )?;
        if trace.ibss_upload.is_none() {
            let ibss_upload =
                transport.upload_exact(&request.remote_ibss, 0o600, &ibss, UPLOAD_TIMEOUT)?;
            trace.ibss_upload = Some((&ibss_upload).into());
        }
        persist_progress_through(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request,
            &mut trace,
            &mut previous_progress_sha256,
            &mut durable_boundary,
            KdfuBoundary::IbssUploaded,
        )?;
        require_ready_output(
            transport.command(&request.complete_inventory_command, STAGE_TIMEOUT)?,
            "Linux kDFU complete inventory",
        )?;
        persist_progress_through(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request,
            &mut trace,
            &mut previous_progress_sha256,
            &mut durable_boundary,
            KdfuBoundary::CompleteInventoryVerified,
        )?;
        persist_progress_through(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request,
            &mut trace,
            &mut previous_progress_sha256,
            &mut durable_boundary,
            KdfuBoundary::TransitionArmed,
        )?;
        let transition = transport.transition(&request.command, KDFU_MARKER, TRANSITION_TIMEOUT)?;
        trace.transition = Some((&transition).into());
        if !transition.dispatched
            || !matches!(
                transition.state,
                TransitionState::Disconnected | TransitionState::Returned
            )
        {
            return Err(refused(
                "the Linux kDFU command did not reach its admitted transition",
            ));
        }
        trace.boundary = KdfuBoundary::TransitionSubmitted;
        let session = observe(KDFU_OBSERVE_TIMEOUT)?;
        trace.observed_device = Some(kdfu_observed_device(session.locked_device()));
        let observation = validate_kdfu_device(target_ecid, session.locked_device())?;
        trace.observation = Some(observation.clone());
        trace.boundary = KdfuBoundary::TargetObserved;
        let receipt = persist_success_receipt(
            records,
            operation,
            ios_identity_receipt_sha256,
            &request.sha256,
            trace.kloader_upload.clone().expect("completed upload"),
            trace.ibss_upload.clone().expect("completed upload"),
            trace.transition.clone().expect("completed transition"),
            observation.clone(),
        )?;
        trace.boundary = KdfuBoundary::ReceiptPersisted;
        Ok((session, observation, receipt.receipt_sha256))
    })();

    match result {
        Ok((session, observation, evidence_sha256)) => {
            before_observe_call(store);
            if let Err(error) =
                store.observe_call(handle, EntryAction::KloaderIbss, &evidence_sha256)
            {
                persist_inspection_receipt(
                    records,
                    operation,
                    ios_identity_receipt_sha256,
                    &request.sha256,
                    &trace,
                    &error,
                )?;
                return Err(error);
            }
            Ok(KdfuReady {
                session,
                observation,
                evidence_sha256,
            })
        }
        Err(error) => block_after_dispatch(
            store,
            handle,
            records,
            operation,
            ios_identity_receipt_sha256,
            &request.sha256,
            &trace,
            error,
        ),
    }
}

struct LinuxKdfuRequest {
    sha256: String,
    kloader: MemberReceipt,
    ibss: MemberReceipt,
    remote_kloader: String,
    remote_ibss: String,
    stage_command: String,
    kloader_inventory_command: String,
    complete_inventory_command: String,
    command: String,
}

fn linux_kdfu_request(
    binding: &RunBinding,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    material: &KdfuMaterial,
    pins: &impl KdfuPins,
) -> Result<LinuxKdfuRequest> {
    require_sha(ios_identity_receipt_sha256, "admitted iOS identity receipt")?;
    let suffix = run_suffix(&binding.run_id, "Linux kDFU")?;
    let remote_stage = format!(
        "/private/var/tmp/orchard-p105-{}-{suffix}",
        operation.as_str()
    );
    let remote_kloader = format!("{remote_stage}/kloader");
    let remote_ibss = format!("{remote_stage}/ibss.raw");
    require_material_binding(
        &material.kloader,
        &binding.routes.native.inputs.ios_kloader,
        "inputs/kloader",
        0o755,
        pins.kloader(),
        "materialized iOS kloader",
    )?;
    require_material_binding(
        &material.ibss,
        &binding.routes.native.inputs.ibss_raw,
        "inputs/iBSS.raw",
        0o644,
        pins.ibss(),
        "materialized raw iBSS",
    )?;
    require_sha(
        &binding.routes.linux.boot_payload_sha256,
        "retained Linux boot payload",
    )?;
    let sha256 = entry::digest_value(&json!({
        "action": EntryAction::KloaderIbss,
        "boot_payload_sha256": binding.routes.linux.boot_payload_sha256,
        "ibss": binding.routes.native.inputs.ibss_raw,
        "ios_identity_receipt_sha256": ios_identity_receipt_sha256,
        "kind": "orchard.external-resize-ios-kloader-linux-request.v1",
        "kloader": binding.routes.native.inputs.ios_kloader,
        "marker": KDFU_MARKER,
        "operation": operation,
        "remote": {
            "ibss": {"mode": 0o600, "path": remote_ibss},
            "kloader": {"mode": 0o700, "path": remote_kloader},
            "stage": remote_stage,
        },
        "schema": 1,
        "target": binding.target,
    }))?;
    let directory_check = format!(
        "test ! -L {remote_stage}; test -d {remote_stage}; test \"$(/usr/bin/stat -f '%u %Lp %l' {remote_stage})\" = '0 700 2'"
    );
    let kloader_inventory = format!(
        "for p in {remote_stage}/* {remote_stage}/.[!.]* {remote_stage}/..?*; do if [ -e \"$p\" ] || [ -L \"$p\" ]; then test \"$p\" = {remote_kloader} || exit 70; fi; done"
    );
    let complete_inventory = format!(
        "for p in {remote_stage}/* {remote_stage}/.[!.]* {remote_stage}/..?*; do if [ -e \"$p\" ] || [ -L \"$p\" ]; then case \"$p\" in {remote_kloader}|{remote_ibss}) : ;; *) exit 70 ;; esac; fi; done"
    );
    let kloader_digest = remote_digest_check(&remote_kloader, pins.kloader().1);
    let ibss_digest = remote_digest_check(&remote_ibss, pins.ibss().1);
    let stage_command = format!(
        "set -eu; if [ ! -e {remote_stage} ] && [ ! -L {remote_stage} ]; then umask 077; /bin/mkdir {remote_stage}; fi; {directory_check}; {complete_inventory}; k=0; i=0; if [ -e {remote_kloader} ] || [ -L {remote_kloader} ]; then test ! -L {remote_kloader}; test -f {remote_kloader}; test \"$(/usr/bin/stat -f '%u %Lp %l %z' {remote_kloader})\" = '0 700 1 {}'; {kloader_digest}; k=1; fi; if [ -e {remote_ibss} ] || [ -L {remote_ibss} ]; then test \"$k\" = 1; test ! -L {remote_ibss}; test -f {remote_ibss}; test \"$(/usr/bin/stat -f '%u %Lp %l %z' {remote_ibss})\" = '0 600 1 {}'; {ibss_digest}; i=1; fi; if [ \"$k$i\" = 00 ]; then printf 'empty\\n'; elif [ \"$k$i\" = 10 ]; then printf 'kloader\\n'; elif [ \"$k$i\" = 11 ]; then printf 'complete\\n'; else exit 70; fi",
        pins.kloader().0,
        pins.ibss().0
    );
    let kloader_inventory_command = format!(
        "set -eu; {directory_check}; {kloader_inventory}; test ! -L {remote_kloader}; test -f {remote_kloader}; test \"$(/usr/bin/stat -f '%u %Lp %l %z' {remote_kloader})\" = '0 700 1 {}'; {kloader_digest}; printf 'ready\\n'",
        pins.kloader().0
    );
    let complete_inventory_check = format!(
        "{directory_check}; {complete_inventory}; test ! -L {remote_kloader}; test -f {remote_kloader}; test \"$(/usr/bin/stat -f '%u %Lp %l %z' {remote_kloader})\" = '0 700 1 {}'; {kloader_digest}; test ! -L {remote_ibss}; test -f {remote_ibss}; test \"$(/usr/bin/stat -f '%u %Lp %l %z' {remote_ibss})\" = '0 600 1 {}'; {ibss_digest}",
        pins.kloader().0,
        pins.ibss().0
    );
    let complete_inventory_command =
        format!("set -eu; {complete_inventory_check}; printf 'ready\\n'");
    let command = format!(
        "set -eu; {complete_inventory_check}; printf '{KDFU_MARKER}\\n'; exec {remote_kloader} {remote_ibss}"
    );
    Ok(LinuxKdfuRequest {
        sha256,
        kloader: binding.routes.native.inputs.ios_kloader.clone(),
        ibss: binding.routes.native.inputs.ibss_raw.clone(),
        remote_kloader,
        remote_ibss,
        stage_command,
        kloader_inventory_command,
        complete_inventory_command,
        command,
    })
}

fn remote_digest_check(path: &str, expected_sha256: &str) -> String {
    format!(
        "if [ -x /usr/bin/openssl ]; then d=$(/usr/bin/openssl dgst -sha256 < {path}); d=${{d##* }}; elif command -v sha256sum >/dev/null 2>&1; then d=$(sha256sum {path}); d=${{d%% *}}; else exit 69; fi; test \"$d\" = {expected_sha256}"
    )
}

fn require_material_binding(
    material: &Member,
    retained: &MemberReceipt,
    path: &str,
    mode: u32,
    pin: (u64, &str),
    name: &str,
) -> Result<()> {
    if material.path != path
        || material.bytes != pin.0
        || material.mode != mode
        || material.sha256 != pin.1
        || retained.path != path
        || retained.bytes != pin.0
        || retained.mode != mode
        || retained.sha256 != pin.1
    {
        return Err(changed(format!("the {name} receipt changed")));
    }
    Ok(())
}

fn exact_materialized_member(
    materialization: &KdfuMaterial,
    material: &Member,
    retained: &MemberReceipt,
    pin: (u64, &str),
    name: &str,
) -> Result<Vec<u8>> {
    require_material_binding(material, retained, &material.path, material.mode, pin, name)?;
    let path = materialization.root.join(&material.path);
    let named = fs::symlink_metadata(&path).context(path.display())?;
    if !named.file_type().is_file()
        || named.uid() != effective_uid()
        || named.nlink() != 1
        || named.mode() & 0o7777 != material.mode
        || named.len() != material.bytes
    {
        return Err(changed(format!("the {name} file metadata changed")));
    }
    let mut file = open_no_follow(&path)?;
    let opened = file.metadata().context(path.display())?;
    if opened.dev() != named.dev() || opened.ino() != named.ino() {
        return Err(changed(format!("the {name} file changed while opening")));
    }
    let mut bytes = Vec::with_capacity(material.bytes as usize);
    file.read_to_end(&mut bytes).context(path.display())?;
    let after = fs::symlink_metadata(&path).context(path.display())?;
    let opened_after = file.metadata().context(path.display())?;
    if after.dev() != opened.dev()
        || after.ino() != opened.ino()
        || opened_after.dev() != opened.dev()
        || opened_after.ino() != opened.ino()
        || bytes.len() as u64 != material.bytes
        || sha256(&bytes) != material.sha256
    {
        return Err(changed(format!("the {name} bytes changed")));
    }
    Ok(bytes)
}

fn open_no_follow(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())
}

fn validate_kdfu_device(target_ecid: u64, device: &Device) -> Result<KdfuObservation> {
    let expected_ecid = format!("{target_ecid:016x}");
    let location = &device.location;
    if device.mode != Mode::Dfu
        || device.system.is_some()
        || device.product.as_deref() != Some("Apple Mobile Device (DFU Mode)")
        || device.identity.chip.as_deref() != Some("8942")
        || device.identity.board_id.as_deref() != Some("0a")
        || device.identity.ecid.as_deref() != Some(expected_ecid.as_str())
        || device.identity.pwned.is_some()
        || location.is_empty()
        || location.len() > 128
        || !location.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(changed(
            "the observed kDFU identity differs from the qualified P105 target",
        ));
    }
    Ok(KdfuObservation {
        location: location.clone(),
        product: device.product.clone().expect("validated product"),
        chip_id: "8942".into(),
        board_id: "0a".into(),
        ecid: expected_ecid,
    })
}

fn kdfu_observed_device(device: &Device) -> KdfuObservedDevice {
    KdfuObservedDevice {
        mode: device.mode.as_str().into(),
        system: device.system.map(|system| system.as_str().into()),
        location: device.location.clone(),
        product: device.product.clone(),
        chip_id: device.identity.chip.clone(),
        board_id: device.identity.board_id.clone(),
        ecid: device.identity.ecid.clone(),
        pwned: device.identity.pwned.clone(),
    }
}

fn require_ready_output(output: RemoteOutput, name: &str) -> Result<()> {
    if output.stdout != b"ready\n" || !output.stderr.is_empty() {
        return Err(refused(format!("the {name} returned unexpected evidence")));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageInventory {
    Empty,
    Kloader,
    Complete,
}

fn require_stage_output(output: RemoteOutput, name: &str) -> Result<StageInventory> {
    if !output.stderr.is_empty() {
        return Err(refused(format!("the {name} wrote a diagnostic")));
    }
    match output.stdout.as_slice() {
        b"empty\n" => Ok(StageInventory::Empty),
        b"kloader\n" => Ok(StageInventory::Kloader),
        b"complete\n" => Ok(StageInventory::Complete),
        _ => Err(refused(format!("the {name} returned unexpected evidence"))),
    }
}

fn reused_upload(path: &str, remote_mode: u32, member: &MemberReceipt) -> KdfuUploadEvidence {
    KdfuUploadEvidence {
        path: path.into(),
        bytes: member.bytes,
        mode: remote_mode,
        sha256: member.sha256.clone(),
        state: "reused".into(),
    }
}

fn reconcile_stage_inventory(
    request: &LinuxKdfuRequest,
    trace: &mut KdfuTrace,
    inventory: StageInventory,
) -> Result<()> {
    match inventory {
        StageInventory::Empty => {
            if trace.kloader_upload.is_some() || trace.ibss_upload.is_some() {
                return Err(changed(
                    "the Linux kDFU stage lost its retained uploaded inputs",
                ));
            }
            trace.boundary = trace.boundary.max(KdfuBoundary::StageCreated);
        }
        StageInventory::Kloader => {
            if trace.ibss_upload.is_some() {
                return Err(changed("the Linux kDFU stage lost its retained raw iBSS"));
            }
            if trace.kloader_upload.is_none() {
                trace.kloader_upload = Some(reused_upload(
                    &request.remote_kloader,
                    0o700,
                    &request.kloader,
                ));
            }
            trace.boundary = trace.boundary.max(KdfuBoundary::KloaderUploaded);
        }
        StageInventory::Complete => {
            if trace.kloader_upload.is_none() {
                trace.kloader_upload = Some(reused_upload(
                    &request.remote_kloader,
                    0o700,
                    &request.kloader,
                ));
            }
            if trace.ibss_upload.is_none() {
                trace.ibss_upload = Some(reused_upload(&request.remote_ibss, 0o600, &request.ibss));
            }
            trace.boundary = trace.boundary.max(KdfuBoundary::CompleteInventoryVerified);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn persist_progress_through(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request: &LinuxKdfuRequest,
    trace: &mut KdfuTrace,
    previous_receipt_sha256: &mut Option<String>,
    durable_boundary: &mut KdfuBoundary,
    boundary: KdfuBoundary,
) -> Result<()> {
    if *durable_boundary >= boundary {
        return Ok(());
    }
    let current = KDFU_PROGRESS_BOUNDARIES
        .iter()
        .position(|candidate| candidate == durable_boundary)
        .ok_or_else(|| format_error("the retained Linux kDFU progress boundary is invalid"))?;
    if KDFU_PROGRESS_BOUNDARIES.get(current + 1) != Some(&boundary) {
        return Err(format_error(
            "the Linux kDFU progress boundary is not contiguous",
        ));
    }
    let actual = trace.boundary.max(boundary);
    trace.boundary = boundary;
    let digest = persist_progress_receipt(
        records,
        operation,
        ios_identity_receipt_sha256,
        request,
        trace,
        previous_receipt_sha256.as_deref(),
    )?;
    trace.boundary = actual;
    *durable_boundary = boundary;
    *previous_receipt_sha256 = Some(digest);
    Ok(())
}

fn persist_progress_receipt(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request: &LinuxKdfuRequest,
    trace: &KdfuTrace,
    previous_receipt_sha256: Option<&str>,
) -> Result<String> {
    let previous_anchor =
        open_progress_anchor(records, operation, ios_identity_receipt_sha256, request)?;
    match (&previous_anchor, previous_receipt_sha256) {
        (None, None) => {}
        (Some(anchor), Some(previous))
            if anchor.progress_receipt_sha256 == previous
                && Some(anchor.completed_boundary)
                    == previous_progress_boundary(trace.boundary) => {}
        _ => {
            return Err(changed(
                "the Linux kDFU progress anchor differs from its receipt chain",
            ))
        }
    }
    let receipt = KdfuProgressReceipt {
        kind: "orchard.external-resize-linux-kdfu-progress.v1".into(),
        schema: 1,
        operation,
        ios_identity_receipt_sha256: ios_identity_receipt_sha256.into(),
        request_sha256: request.sha256.clone(),
        completed_boundary: trace.boundary,
        previous_receipt_sha256: previous_receipt_sha256.map(str::to_owned),
        kloader_upload: trace.kloader_upload.clone(),
        ibss_upload: trace.ibss_upload.clone(),
        receipt_sha256: String::new(),
    };
    validate_progress_receipt(&receipt, operation, ios_identity_receipt_sha256, request)?;
    let bytes = encode_receipt(&receipt)?;
    persist_receipt(
        records,
        &progress_receipt_name(operation, trace.boundary),
        &bytes,
    )?;
    let retained: KdfuProgressReceipt = decode_receipt(&bytes, "Linux kDFU progress")?;
    let anchor = KdfuProgressAnchor {
        kind: "orchard.external-resize-linux-kdfu-progress-anchor.v1".into(),
        schema: 1,
        operation,
        ios_identity_receipt_sha256: ios_identity_receipt_sha256.into(),
        request_sha256: request.sha256.clone(),
        completed_boundary: retained.completed_boundary,
        progress_receipt_sha256: retained.receipt_sha256.clone(),
        previous_anchor_sha256: previous_anchor.map(|anchor| anchor.receipt_sha256),
        receipt_sha256: String::new(),
    };
    validate_progress_anchor(&anchor, operation, ios_identity_receipt_sha256, request)?;
    let anchor_bytes = encode_receipt(&anchor)?;
    persist_replaceable_receipt(records, &progress_anchor_name(operation), &anchor_bytes)?;
    let retained_anchor: KdfuProgressAnchor =
        decode_receipt(&anchor_bytes, "Linux kDFU progress anchor")?;
    if retained_anchor.progress_receipt_sha256 != retained.receipt_sha256 {
        return Err(changed("the Linux kDFU progress anchor changed"));
    }
    Ok(retained.receipt_sha256)
}

fn open_progress_chain(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request: &LinuxKdfuRequest,
) -> Result<Option<KdfuProgress>> {
    let mut previous = None;
    let mut retained = None;
    let mut gap = false;
    for boundary in KDFU_PROGRESS_BOUNDARIES {
        let name = progress_receipt_name(operation, *boundary);
        if !receipt_exists(records, &name)? {
            gap = true;
            continue;
        }
        if gap {
            return Err(changed("the Linux kDFU progress receipt chain has a gap"));
        }
        let bytes = read_receipt(records, &name)?;
        let receipt: KdfuProgressReceipt = decode_receipt(&bytes, "Linux kDFU progress")?;
        validate_progress_receipt(&receipt, operation, ios_identity_receipt_sha256, request)?;
        if receipt.completed_boundary != *boundary || receipt.previous_receipt_sha256 != previous {
            return Err(changed("the Linux kDFU progress receipt chain changed"));
        }
        previous = Some(receipt.receipt_sha256.clone());
        retained = Some(KdfuProgress {
            trace: KdfuTrace {
                boundary: receipt.completed_boundary,
                kloader_upload: receipt.kloader_upload,
                ibss_upload: receipt.ibss_upload,
                transition: None,
                observation: None,
                observed_device: None,
            },
            receipt_sha256: receipt.receipt_sha256,
        });
    }
    let anchor = open_progress_anchor(records, operation, ios_identity_receipt_sha256, request)?;
    match (&retained, &anchor) {
        (None, None) => {}
        (Some(progress), Some(anchor))
            if anchor.completed_boundary == progress.trace.boundary
                && anchor.progress_receipt_sha256 == progress.receipt_sha256 => {}
        _ => return Err(changed("the Linux kDFU progress high-water anchor changed")),
    }
    Ok(retained)
}

fn open_progress_anchor(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request: &LinuxKdfuRequest,
) -> Result<Option<KdfuProgressAnchor>> {
    let name = progress_anchor_name(operation);
    if !receipt_exists(records, &name)? {
        return Ok(None);
    }
    let bytes = read_receipt(records, &name)?;
    let anchor: KdfuProgressAnchor = decode_receipt(&bytes, "Linux kDFU progress anchor")?;
    validate_progress_anchor(&anchor, operation, ios_identity_receipt_sha256, request)?;
    Ok(Some(anchor))
}

fn validate_progress_anchor(
    anchor: &KdfuProgressAnchor,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request: &LinuxKdfuRequest,
) -> Result<()> {
    if anchor.kind != "orchard.external-resize-linux-kdfu-progress-anchor.v1"
        || anchor.schema != 1
        || anchor.operation != operation
        || anchor.ios_identity_receipt_sha256 != ios_identity_receipt_sha256
        || anchor.request_sha256 != request.sha256
        || !KDFU_PROGRESS_BOUNDARIES.contains(&anchor.completed_boundary)
    {
        return Err(changed(
            "the durable Linux kDFU progress anchor names another request",
        ));
    }
    require_sha(
        &anchor.ios_identity_receipt_sha256,
        "admitted iOS identity receipt",
    )?;
    require_sha(
        &anchor.progress_receipt_sha256,
        "Linux kDFU progress receipt anchor",
    )?;
    if let Some(previous) = &anchor.previous_anchor_sha256 {
        require_sha(previous, "previous Linux kDFU progress anchor")?;
    }
    Ok(())
}

fn previous_progress_boundary(boundary: KdfuBoundary) -> Option<KdfuBoundary> {
    let at = KDFU_PROGRESS_BOUNDARIES
        .iter()
        .position(|candidate| *candidate == boundary)?;
    at.checked_sub(1)
        .and_then(|previous| KDFU_PROGRESS_BOUNDARIES.get(previous).copied())
}

fn validate_progress_receipt(
    receipt: &KdfuProgressReceipt,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request: &LinuxKdfuRequest,
) -> Result<()> {
    if receipt.kind != "orchard.external-resize-linux-kdfu-progress.v1"
        || receipt.schema != 1
        || receipt.operation != operation
        || receipt.ios_identity_receipt_sha256 != ios_identity_receipt_sha256
        || receipt.request_sha256 != request.sha256
        || !KDFU_PROGRESS_BOUNDARIES.contains(&receipt.completed_boundary)
    {
        return Err(changed(
            "the durable Linux kDFU progress names another request",
        ));
    }
    require_sha(
        &receipt.ios_identity_receipt_sha256,
        "admitted iOS identity receipt",
    )?;
    if let Some(previous) = &receipt.previous_receipt_sha256 {
        require_sha(previous, "previous Linux kDFU progress receipt")?;
    }
    let kloader_required = receipt.completed_boundary >= KdfuBoundary::KloaderUploaded;
    let ibss_required = receipt.completed_boundary >= KdfuBoundary::IbssUploaded;
    match (&receipt.kloader_upload, kloader_required) {
        (Some(upload), true) => validate_progress_upload(
            upload,
            &request.remote_kloader,
            0o700,
            &request.kloader,
            "Linux kDFU kloader progress",
        )?,
        (None, false) => {}
        _ => return Err(changed("the Linux kDFU kloader progress is inconsistent")),
    }
    match (&receipt.ibss_upload, ibss_required) {
        (Some(upload), true) => validate_progress_upload(
            upload,
            &request.remote_ibss,
            0o600,
            &request.ibss,
            "Linux kDFU raw iBSS progress",
        )?,
        (None, false) => {}
        _ => return Err(changed("the Linux kDFU raw iBSS progress is inconsistent")),
    }
    Ok(())
}

fn validate_progress_upload(
    upload: &KdfuUploadEvidence,
    path: &str,
    mode: u32,
    member: &MemberReceipt,
    name: &str,
) -> Result<()> {
    if upload.path != path
        || upload.bytes != member.bytes
        || upload.mode != mode
        || upload.sha256 != member.sha256
        || !matches!(upload.state.as_str(), "created" | "reused")
    {
        return Err(changed(format!("the {name} changed")));
    }
    Ok(())
}

fn block_after_dispatch<T>(
    store: &mut entry::Store,
    handle: entry::EntryHandle,
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request_sha256: &str,
    trace: &KdfuTrace,
    error: Error,
) -> Result<T> {
    let receipt = persist_inspection_receipt(
        records,
        operation,
        ios_identity_receipt_sha256,
        request_sha256,
        trace,
        &error,
    )?;
    store.inspection_required(handle, &receipt.receipt_sha256)?;
    Err(error)
}

fn persist_success_receipt(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request_sha256: &str,
    kloader_upload: KdfuUploadEvidence,
    ibss_upload: KdfuUploadEvidence,
    transition: KdfuTransitionEvidence,
    observation: KdfuObservation,
) -> Result<KdfuSuccessReceipt> {
    let receipt = KdfuSuccessReceipt {
        kind: "orchard.external-resize-linux-kdfu-observation.v2".into(),
        schema: 2,
        operation,
        ios_identity_receipt_sha256: ios_identity_receipt_sha256.into(),
        request_sha256: request_sha256.into(),
        last_completed_boundary: KdfuBoundary::TargetObserved,
        kloader_upload,
        ibss_upload,
        transition,
        observation,
        receipt_sha256: String::new(),
    };
    let bytes = encode_receipt(&receipt)?;
    persist_receipt(records, &success_receipt_name(operation), &bytes)?;
    decode_success_receipt(
        &bytes,
        operation,
        ios_identity_receipt_sha256,
        request_sha256,
    )
}

fn open_success_receipt(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request_sha256: &str,
) -> Result<KdfuSuccessReceipt> {
    let bytes = read_receipt(records, &success_receipt_name(operation))?;
    decode_success_receipt(
        &bytes,
        operation,
        ios_identity_receipt_sha256,
        request_sha256,
    )
}

fn open_success_receipt_for_resume(
    records: &Path,
    operation: Operation,
) -> Result<KdfuSuccessReceipt> {
    let bytes = read_receipt(records, &success_receipt_name(operation))?;
    let receipt: KdfuSuccessReceipt = decode_receipt(&bytes, "Linux kDFU observation")?;
    if receipt.kind != "orchard.external-resize-linux-kdfu-observation.v2"
        || receipt.schema != 2
        || receipt.operation != operation
        || receipt.last_completed_boundary != KdfuBoundary::TargetObserved
    {
        return Err(changed(
            "the durable Linux kDFU observation names another transition",
        ));
    }
    require_sha(
        &receipt.ios_identity_receipt_sha256,
        "admitted iOS identity receipt",
    )?;
    require_sha(&receipt.request_sha256, "Linux kDFU request")?;
    Ok(receipt)
}

fn decode_success_receipt(
    bytes: &[u8],
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request_sha256: &str,
) -> Result<KdfuSuccessReceipt> {
    let receipt: KdfuSuccessReceipt = decode_receipt(bytes, "Linux kDFU observation")?;
    if receipt.kind != "orchard.external-resize-linux-kdfu-observation.v2"
        || receipt.schema != 2
        || receipt.operation != operation
        || receipt.ios_identity_receipt_sha256 != ios_identity_receipt_sha256
        || receipt.request_sha256 != request_sha256
        || receipt.last_completed_boundary != KdfuBoundary::TargetObserved
    {
        return Err(changed(
            "the durable Linux kDFU observation names another transition",
        ));
    }
    Ok(receipt)
}

fn validate_success_receipt(
    receipt: &KdfuSuccessReceipt,
    request: &LinuxKdfuRequest,
    target_ecid: u64,
) -> Result<()> {
    validate_progress_upload(
        &receipt.kloader_upload,
        &request.remote_kloader,
        0o700,
        &request.kloader,
        "Linux kDFU kloader observation",
    )?;
    validate_progress_upload(
        &receipt.ibss_upload,
        &request.remote_ibss,
        0o600,
        &request.ibss,
        "Linux kDFU raw iBSS observation",
    )?;
    require_sha(
        &receipt.transition.stdout_sha256,
        "Linux kDFU transition stdout",
    )?;
    require_sha(
        &receipt.transition.stderr_sha256,
        "Linux kDFU transition stderr",
    )?;
    if !receipt.transition.dispatched
        || !receipt.transition.marker_observed
        || !matches!(
            receipt.transition.state.as_str(),
            "disconnected" | "returned"
        )
        || receipt.transition.stdout_sha256 != sha256(format!("{KDFU_MARKER}\n").as_bytes())
    {
        return Err(changed(
            "the durable Linux kDFU transition evidence changed",
        ));
    }
    if receipt.observation.ecid != format!("{target_ecid:016x}")
        || receipt.observation.product != "Apple Mobile Device (DFU Mode)"
        || receipt.observation.chip_id != "8942"
        || receipt.observation.board_id != "0a"
        || receipt.observation.location.is_empty()
        || receipt.observation.location.len() > 128
        || !receipt
            .observation
            .location
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(changed(
            "the durable kDFU observation differs from the qualified P105",
        ));
    }
    Ok(())
}

fn persist_inspection_receipt(
    records: &Path,
    operation: Operation,
    ios_identity_receipt_sha256: &str,
    request_sha256: &str,
    trace: &KdfuTrace,
    error: &Error,
) -> Result<KdfuInspectionReceipt> {
    let receipt = KdfuInspectionReceipt {
        kind: "orchard.external-resize-linux-kdfu-inspection.v2".into(),
        schema: 2,
        operation,
        ios_identity_receipt_sha256: ios_identity_receipt_sha256.into(),
        request_sha256: request_sha256.into(),
        last_completed_boundary: trace.boundary.clone(),
        kloader_upload: trace.kloader_upload.clone(),
        ibss_upload: trace.ibss_upload.clone(),
        transition: trace.transition.clone(),
        observation: trace.observation.clone(),
        observed_device: trace.observed_device.clone(),
        error_code: format!("{:?}", error.code),
        error_message_sha256: sha256(error.message.as_bytes()),
        receipt_sha256: String::new(),
    };
    let bytes = encode_receipt(&receipt)?;
    persist_receipt(records, &inspection_receipt_name(operation), &bytes)?;
    decode_receipt(&bytes, "Linux kDFU inspection")
}

fn success_receipt_name(operation: Operation) -> String {
    format!("linux-kdfu-{}-observation.json", operation.as_str())
}

fn inspection_receipt_name(operation: Operation) -> String {
    format!("linux-kdfu-{}-inspection.json", operation.as_str())
}

fn progress_receipt_name(operation: Operation, boundary: KdfuBoundary) -> String {
    format!(
        "linux-kdfu-{}-progress-{}.json",
        operation.as_str(),
        boundary_name(boundary)
    )
}

fn progress_anchor_name(operation: Operation) -> String {
    format!("linux-kdfu-{}-progress-anchor.json", operation.as_str())
}

fn boundary_name(boundary: KdfuBoundary) -> &'static str {
    match boundary {
        KdfuBoundary::IntentPersisted => "intent-persisted",
        KdfuBoundary::StageCreated => "stage-created",
        KdfuBoundary::KloaderUploaded => "kloader-uploaded",
        KdfuBoundary::KloaderInventoryVerified => "kloader-inventory-verified",
        KdfuBoundary::IbssUploaded => "ibss-uploaded",
        KdfuBoundary::CompleteInventoryVerified => "complete-inventory-verified",
        KdfuBoundary::TransitionArmed => "transition-armed",
        KdfuBoundary::TransitionSubmitted => "transition-submitted",
        KdfuBoundary::TargetObserved => "target-observed",
        KdfuBoundary::ReceiptPersisted => "receipt-persisted",
    }
}

fn encode_receipt<T: Serialize>(receipt: &T) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(receipt)
        .map_err(|error| format_error(format!("cannot encode Linux kDFU receipt: {error}")))?;
    value
        .as_object_mut()
        .ok_or_else(|| format_error("the Linux kDFU receipt is not one object"))?
        .remove("receipt_sha256");
    let digest = entry::digest_value(&value)?;
    value
        .as_object_mut()
        .expect("Linux kDFU receipt object")
        .insert("receipt_sha256".into(), Value::String(digest));
    canonical_receipt_bytes(&value)
}

fn decode_receipt<T>(bytes: &[u8], name: &str) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format_error(format!("the durable {name} is invalid JSON: {error}")))?;
    if canonical_receipt_bytes(&value)? != bytes {
        return Err(format_error(format!(
            "the durable {name} is not canonical JSON"
        )));
    }
    let mut body = value
        .as_object()
        .cloned()
        .ok_or_else(|| format_error(format!("the durable {name} is not one object")))?;
    let receipt = body
        .remove("receipt_sha256")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| format_error(format!("the durable {name} has no receipt digest")))?;
    require_sha(&receipt, name)?;
    if receipt != entry::digest_value(&Value::Object(body))? {
        return Err(changed(format!("the durable {name} digest changed")));
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format_error(format!("the durable {name} schema is invalid: {error}")))
}

fn canonical_receipt_bytes(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical_receipt(value.clone()))
        .map_err(|error| format_error(format!("cannot encode canonical receipt JSON: {error}")))
}

fn canonical_receipt(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical_receipt).collect()),
        Value::Object(values) => {
            let mut ordered = Map::new();
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_by(|left, right| left.0.cmp(&right.0));
            for (key, value) in values {
                ordered.insert(key, canonical_receipt(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

fn persist_receipt(records: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    validate_receipt_directory(records)?;
    let target = records.join(name);
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            recover_linked_receipt(records, name, &target, bytes)?;
            if read_private_receipt_file(&target)? == bytes {
                File::open(records)?.sync_all().context(records.display())?;
                return Ok(());
            }
            return Err(changed(format!("the durable {name} changed")));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::from(error).context(target.display())),
    }
    let sequence = RECEIPT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = records.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence));
    let result = (|| {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        let mut file = options.open(&temporary).context(temporary.display())?;
        file.write_all(bytes).context(temporary.display())?;
        file.sync_all().context(temporary.display())?;
        validate_receipt_file(&temporary, &file, bytes.len() as u64, 1)?;
        match fs::hard_link(&temporary, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_file(&temporary).context(temporary.display())?;
                if read_private_receipt_file(&target)? == bytes {
                    File::open(records)?.sync_all().context(records.display())?;
                    return Ok(());
                }
                return Err(changed(format!("the durable {name} changed")));
            }
            Err(error) => return Err(Error::from(error).context(target.display())),
        }
        fs::remove_file(&temporary).context(temporary.display())?;
        File::open(records)?.sync_all().context(records.display())?;
        if read_private_receipt_file(&target)? != bytes {
            return Err(changed(format!("the durable {name} readback changed")));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn persist_replaceable_receipt(records: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    validate_receipt_directory(records)?;
    let target = records.join(name);
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            let _ = read_private_receipt_file(&target)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::from(error).context(target.display())),
    }
    let sequence = RECEIPT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = records.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence));
    let result = (|| {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        let mut file = options.open(&temporary).context(temporary.display())?;
        file.write_all(bytes).context(temporary.display())?;
        file.sync_all().context(temporary.display())?;
        validate_receipt_file(&temporary, &file, bytes.len() as u64, 1)?;
        fs::rename(&temporary, &target).context(target.display())?;
        File::open(records)?.sync_all().context(records.display())?;
        if read_private_receipt_file(&target)? != bytes {
            return Err(changed(format!("the durable {name} readback changed")));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn recover_linked_receipt(records: &Path, name: &str, target: &Path, bytes: &[u8]) -> Result<()> {
    let named = fs::symlink_metadata(target).context(target.display())?;
    if named.nlink() == 1 {
        return Ok(());
    }
    if !named.file_type().is_file()
        || named.uid() != effective_uid()
        || named.mode() & 0o7777 != 0o600
        || named.nlink() != 2
        || named.len() != bytes.len() as u64
    {
        return Err(changed("the durable Linux kDFU receipt metadata changed"));
    }
    let prefix = format!(".{name}.");
    let mut linked = None;
    for entry in fs::read_dir(records).context(records.display())? {
        let entry = entry.context(records.display())?;
        let file_name = entry
            .file_name()
            .into_string()
            .map_err(|_| changed("the Linux kDFU receipt directory has a non-UTF-8 member"))?;
        let Some(sequence) = file_name
            .strip_prefix(&prefix)
            .and_then(|value| value.strip_suffix(".tmp"))
        else {
            continue;
        };
        let Some((pid, counter)) = sequence.split_once('.') else {
            continue;
        };
        if pid.is_empty()
            || counter.is_empty()
            || !pid.bytes().all(|byte| byte.is_ascii_digit())
            || !counter.bytes().all(|byte| byte.is_ascii_digit())
        {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).context(path.display())?;
        if metadata.file_type().is_file()
            && metadata.dev() == named.dev()
            && metadata.ino() == named.ino()
        {
            if linked.replace(path).is_some() {
                return Err(changed(
                    "the durable Linux kDFU receipt has multiple temporary links",
                ));
            }
        }
    }
    let linked = linked
        .ok_or_else(|| changed("the durable Linux kDFU receipt has an unexplained extra link"))?;
    let mut file = open_no_follow(target)?;
    let opened = file.metadata().context(target.display())?;
    if opened.dev() != named.dev() || opened.ino() != named.ino() {
        return Err(changed(
            "the durable Linux kDFU receipt changed while recovering",
        ));
    }
    let mut observed = Vec::with_capacity(bytes.len());
    (&mut file)
        .take(MAX_RECEIPT + 1)
        .read_to_end(&mut observed)
        .context(target.display())?;
    if observed != bytes {
        return Err(changed(format!("the durable {name} changed")));
    }
    fs::remove_file(&linked).context(linked.display())?;
    File::open(records)?.sync_all().context(records.display())?;
    Ok(())
}

fn read_receipt(records: &Path, name: &str) -> Result<Vec<u8>> {
    validate_receipt_directory(records)?;
    let path = records.join(name);
    let metadata = fs::symlink_metadata(&path).context(path.display())?;
    if metadata.nlink() == 2 {
        let bytes = read_private_receipt_file_with_links(&path, 2)?;
        recover_linked_receipt(records, name, &path, &bytes)?;
    }
    read_private_receipt_file(&path)
}

fn receipt_exists(records: &Path, name: &str) -> Result<bool> {
    validate_receipt_directory(records)?;
    match fs::symlink_metadata(records.join(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::from(error).context(records.join(name).display())),
    }
}

fn read_private_receipt_file(path: &Path) -> Result<Vec<u8>> {
    read_private_receipt_file_with_links(path, 1)
}

fn read_private_receipt_file_with_links(path: &Path, links: u64) -> Result<Vec<u8>> {
    let named = fs::symlink_metadata(path).context(path.display())?;
    if !named.file_type().is_file()
        || named.uid() != effective_uid()
        || named.mode() & 0o7777 != 0o600
        || named.nlink() != links
        || named.len() == 0
        || named.len() > MAX_RECEIPT
    {
        return Err(changed("the durable Linux kDFU receipt metadata changed"));
    }
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let mut file = options.open(path).context(path.display())?;
    validate_receipt_file(path, &file, named.len(), links)?;
    let mut bytes = Vec::with_capacity(named.len() as usize);
    (&mut file)
        .take(MAX_RECEIPT + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    validate_receipt_file(path, &file, named.len(), links)?;
    let after = fs::symlink_metadata(path).context(path.display())?;
    if after.dev() != named.dev() || after.ino() != named.ino() || bytes.len() as u64 != named.len()
    {
        return Err(changed(
            "the durable Linux kDFU receipt changed while reading",
        ));
    }
    Ok(bytes)
}

fn validate_receipt_file(path: &Path, file: &File, bytes: u64, links: u64) -> Result<()> {
    let named = fs::symlink_metadata(path).context(path.display())?;
    let opened = file.metadata().context(path.display())?;
    if !named.file_type().is_file()
        || named.uid() != effective_uid()
        || named.mode() & 0o7777 != 0o600
        || named.nlink() != links
        || named.len() != bytes
        || opened.dev() != named.dev()
        || opened.ino() != named.ino()
    {
        return Err(changed("the durable Linux kDFU receipt metadata changed"));
    }
    Ok(())
}

fn validate_receipt_directory(records: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(records).context(records.display())?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(changed("the Linux kDFU receipt directory changed"));
    }
    Ok(())
}

fn require_ios_operation(operation: Operation) -> Result<()> {
    if matches!(
        operation,
        Operation::IosPrepare
            | Operation::IosPlan
            | Operation::IosShrink
            | Operation::IosCollectTicket
            | Operation::IosVerify
    ) {
        Ok(())
    } else {
        Err(refused("the operation does not use the iOS driver route"))
    }
}

fn require_linux_operation(operation: Operation) -> Result<()> {
    if matches!(
        operation,
        Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall
    ) {
        Ok(())
    } else {
        Err(refused(
            "the operation does not use the Linux recovery route",
        ))
    }
}

fn target_ecid(binding: &RunBinding) -> Result<u64> {
    let target = &binding.target;
    let hex = target.ecid.strip_prefix("0x").unwrap_or_default();
    let ecid = u64::from_str_radix(hex, 16).unwrap_or_default();
    if target.board != "p105"
        || target.hardware_model != "p105ap"
        || target.product != "iPad2,5"
        || target.ios_build != "13G36"
        || target.capacity_bytes != 64_000_000_000
        || ecid == 0
        || format!("0x{ecid:x}") != target.ecid
    {
        return Err(changed("the entry target is not the qualified P105"));
    }
    Ok(ecid)
}

fn require_udid(udid: &str) -> Result<()> {
    if udid.len() != IOS_UDID_BYTES
        || !udid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error("the iOS UDID is not canonical"));
    }
    Ok(())
}

fn run_suffix(run_id: &str, name: &str) -> Result<String> {
    let suffix: String = run_id
        .chars()
        .filter(|character| *character != '-')
        .collect();
    if suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!("the {name} run ID is invalid")));
    }
    Ok(suffix)
}

fn require_sha(value: &str, name: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format_error(format!("the {name} SHA-256 is invalid")));
    }
    Ok(())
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

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message.into())
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::journal::{
        ContentReceipt, LinuxRouteBinding, NativeInputsBinding, NativeMaterializationBinding,
        NativePublicKeyBinding, NativeRouteBinding, ProviderBinding, ReleaseBinding, RouteBinding,
        TargetBinding,
    };
    use crate::external_resize::transport::{
        CapturedCommand, CapturedStatus, SshCommandRunner, UploadState,
    };
    use flate2::{write::GzEncoder, Compression};
    use orchard_usb::{Identity, System};
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use tempfile::TempDir;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const UDID: &str = "af73dd5a34c97619915b3befa86654b54b97b1be";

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

    fn binding(kloader: &MemberReceipt, ibss: &MemberReceipt) -> RunBinding {
        RunBinding {
            board_data: super::super::journal::test_board_data_binding(),
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: TargetBinding {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                ecid: "0x1f5e41c7da8".into(),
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
                        repository: "example/native-provider".into(),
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
                    host_key: member("etc/ssh/ssh_host_ed25519_key.pub", 1, 0o644, D),
                    inputs: NativeInputsBinding {
                        ios_kloader: kloader.clone(),
                        ibss_raw: ibss.clone(),
                        ibec_raw: member("inputs/iBEC.raw", 1, 0o644, C),
                        ramdisk: member("inputs/ramdisk.dmg", 1, 0o600, D),
                        devicetree_img3: member("inputs/devicetree.img3", 1, 0o644, A),
                        kernelcache_img3: member("inputs/kernelcache.img3", 1, 0o644, B),
                        recovery_marker: member("inputs/recovery-marker", 1, 0o644, C),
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
        }
    }

    fn private_run() -> (TempDir, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        (temporary, run)
    }

    struct FakeIos {
        alias: String,
        config: PathBuf,
        evidence: TransportEvidence,
        admissions: usize,
        fail: bool,
        identity_ecid: String,
        product: String,
        build: String,
        bound_ecid: String,
        uploads: usize,
        commands: usize,
        replace_evidence_after_command: Option<usize>,
        stage_result: Option<Vec<u8>>,
        wrong_upload_receipt: bool,
    }

    impl IosAdmission for FakeIos {
        fn admit(&mut self) -> Result<Admission> {
            self.admissions += 1;
            if self.fail {
                Err(refused("injected iOS admission failure"))
            } else {
                Ok(Admission::Opened)
            }
        }

        fn evidence(&self) -> Result<TransportEvidence> {
            Ok(self.evidence.clone())
        }

        fn alias(&self) -> &str {
            &self.alias
        }

        fn config(&self) -> &Path {
            &self.config
        }

        fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
            assert_eq!(timeout, IDENTITY_TIMEOUT);
            let stdout = if command == IOS_IDENTITY_COMMAND {
                format!("  | \"unique-chip-id\" = <{}>\n", self.identity_ecid).into_bytes()
            } else if command == IOS_PLATFORM_COMMAND {
                format!("{}\n{}\n", self.product, self.build).into_bytes()
            } else if command.contains("orchard-p105-identity-")
                && command.contains("printf 'empty\\n'")
                && command.contains("printf 'reused\\n'")
            {
                if let Some(result) = &self.stage_result {
                    result.clone()
                } else if self.uploads == 0 {
                    b"empty\n".to_vec()
                } else {
                    b"reused\n".to_vec()
                }
            } else if command.contains("orchard-p105-identity-")
                && command.ends_with("printf 'ready\\n'")
            {
                b"ready\n".to_vec()
            } else if command.ends_with(" identity-bound 1f5e41c7da8") {
                serde_json::to_vec(&json!({
                    "schemaVersion": 1,
                    "scope": "device_identity",
                    "productType": self.product,
                    "buildVersion": self.build,
                    "ecid": self.bound_ecid,
                }))
                .unwrap()
            } else {
                return Err(refused("unexpected fake iOS command"));
            };
            self.commands += 1;
            if self.replace_evidence_after_command == Some(self.commands) {
                self.evidence.config_sha256 = D.into();
            }
            Ok(RemoteOutput {
                stdout,
                stderr: Vec::new(),
            })
        }

        fn upload_exact(
            &mut self,
            path: &str,
            mode: u32,
            bytes: &[u8],
            timeout: Duration,
        ) -> Result<UploadReceipt> {
            assert!(path.starts_with("/private/var/root/orchard-p105-identity-"));
            assert!(path.ends_with("/resize-hfs-cli"));
            assert_eq!(mode, 0o700);
            assert_eq!(timeout, UPLOAD_TIMEOUT);
            self.uploads += 1;
            Ok(UploadReceipt {
                path: if self.wrong_upload_receipt {
                    "/private/var/root/another-worker".into()
                } else {
                    path.into()
                },
                bytes: bytes.len() as u64,
                mode,
                sha256: sha256(bytes),
                state: if self.uploads == 1 {
                    UploadState::Created
                } else {
                    UploadState::Reused
                },
            })
        }
    }

    fn fake_ios(run: &Path) -> FakeIos {
        let alias = "orchard-resize-ios-1f5e41c7da8".to_string();
        FakeIos {
            config: run.join("ios-ssh-config"),
            evidence: TransportEvidence {
                alias: alias.clone(),
                config_sha256: A.into(),
                known_hosts_sha256: B.into(),
                host_key_blob_sha256: C.into(),
            },
            alias,
            admissions: 0,
            fail: false,
            identity_ecid: "a87d1ce4f5010000".into(),
            product: "iPad2,5".into(),
            build: "13G36".into(),
            bound_ecid: "0x1f5e41c7da8".into(),
            uploads: 0,
            commands: 0,
            replace_evidence_after_command: None,
            stage_result: None,
            wrong_upload_receipt: false,
        }
    }

    fn identity_worker() -> IosIdentityWorker {
        let bytes = b"fixture identity-bound worker".to_vec();
        IosIdentityWorker {
            package_sha256: A.into(),
            worker_sha256: sha256(&bytes),
            bytes,
        }
    }

    fn ar_member(name: &str, data: &[u8]) -> Vec<u8> {
        let mut header = [b' '; 60];
        let name = format!("{}/", name);
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[16] = b'0';
        header[28] = b'0';
        header[34] = b'0';
        header[40..46].copy_from_slice(b"100644");
        let size = data.len().to_string();
        header[48..48 + size.len()].copy_from_slice(size.as_bytes());
        header[58] = 0x60;
        header[59] = b'\n';
        let mut member = header.to_vec();
        member.extend_from_slice(data);
        if data.len() & 1 == 1 {
            member.push(b'\n');
        }
        member
    }

    fn driver_with_package(run: &Path, worker: &[u8]) -> Driver {
        let tar = orchard_formats::tar::write(&[orchard_formats::tar::Entry {
            path: IOS_WORKER_ARCHIVE_PATH,
            mode: 0o700,
            data: worker,
        }])
        .unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar).unwrap();
        let data = encoder.finish().unwrap();
        let mut package = b"!<arch>\n".to_vec();
        package.extend(ar_member("debian-binary", b"2.0\n"));
        package.extend(ar_member("control.tar.gz", b"control"));
        package.extend(ar_member("data.tar.gz", &data));
        let path = run.join(IOS_PACKAGE_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &package).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        Driver {
            root: run.to_owned(),
            entrypoint: run.join("driver/resize-hfs"),
            platform: "darwin-arm64".into(),
            protocol: 1,
            index_sha256: A.into(),
            archive_sha256: B.into(),
            manifest_sha256: C.into(),
            source_repository: "shaynelegault/resize-hfs".into(),
            source_revision: "1111111111111111111111111111111111111111".into(),
            driver_revision: "2222222222222222222222222222222222222222".into(),
            driver_topics: [
                "3333333333333333333333333333333333333333".into(),
                "4444444444444444444444444444444444444444".into(),
                "5555555555555555555555555555555555555555".into(),
                "6666666666666666666666666666666666666666".into(),
            ],
            ios_package_sha256: sha256(&package),
            ios_worker_sha256: sha256(worker),
            orchard_recovery_revision: "7777777777777777777777777777777777777777".into(),
            storage_fence_sha256: D.into(),
            target: crate::external_resize::artifact::Target {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                capacity_bytes: 64_000_000_000,
                data_target_bytes: 40 << 30,
            },
        }
    }

    #[test]
    fn identity_worker_is_reauthenticated_from_the_verified_debian_package() {
        let (_temporary, run) = private_run();
        let bytes = b"qualified identity-bound worker";
        let driver = driver_with_package(&run, bytes);
        let worker = IosIdentityWorker::from_driver(&driver).unwrap();
        assert_eq!(worker.bytes, bytes);
        assert_eq!(worker.worker_sha256, sha256(bytes));

        let path = run.join(IOS_PACKAGE_PATH);
        let mut changed = fs::read(&path).unwrap();
        let end = changed.len() - 1;
        changed[end] ^= 1;
        fs::write(&path, changed).unwrap();
        assert_eq!(
            IosIdentityWorker::from_driver(&driver).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    fn normal_device() -> Device {
        Device {
            mode: Mode::Normal,
            system: None,
            location: "0x2110000".into(),
            product: Some("iPad".into()),
            identity: Identity {
                udid: Some(UDID.into()),
                ..Identity::default()
            },
        }
    }

    #[test]
    fn ios_admission_binds_the_exact_session_and_rejects_drift() {
        let (_temporary, run) = private_run();
        let kloader = member("inputs/kloader", 1, 0o755, A);
        let ibss = member("inputs/iBSS.raw", 1, 0o644, B);
        let binding = binding(&kloader, &ibss);
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = fake_ios(&run);
        let worker = identity_worker();
        let (session, identity_receipt_sha256) = admit_ios_with(
            &mut store,
            &binding,
            Operation::IosPrepare,
            UDID,
            &normal_device(),
            &worker,
            &mut transport,
        )
        .unwrap();
        assert_eq!(session.ssh.alias, transport.alias);
        assert_eq!(session.ssh.config, transport.config);
        require_sha(&identity_receipt_sha256, "test iOS identity receipt").unwrap();
        assert_eq!(transport.admissions, 1);
        assert_eq!(transport.uploads, 1);
        let handle = store.start(Operation::IosPrepare).unwrap();
        assert_eq!(
            store.record(handle).unwrap().state,
            entry::EntryState::Ready
        );

        let (_session, reopened_identity) = admit_ios_with(
            &mut store,
            &binding,
            Operation::IosPrepare,
            UDID,
            &normal_device(),
            &worker,
            &mut transport,
        )
        .unwrap();
        assert_eq!(reopened_identity, identity_receipt_sha256);
        assert_eq!(transport.uploads, 2);

        transport.evidence.host_key_blob_sha256 = D.into();
        assert_eq!(
            admit_ios_with(
                &mut store,
                &binding,
                Operation::IosPrepare,
                UDID,
                &normal_device(),
                &worker,
                &mut transport,
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        assert_eq!(
            admit_ios_with(
                &mut store,
                &binding,
                Operation::LinuxPreflight,
                UDID,
                &normal_device(),
                &worker,
                &mut transport,
            )
            .unwrap_err()
            .code,
            Code::Refused
        );
    }

    #[test]
    fn ios_transport_replacement_during_identity_proof_is_rejected() {
        let (_temporary, run) = private_run();
        let binding = binding(
            &member("inputs/kloader", 1, 0o755, A),
            &member("inputs/iBSS.raw", 1, 0o644, B),
        );
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = fake_ios(&run);
        transport.replace_evidence_after_command = Some(1);
        let error = admit_ios_with(
            &mut store,
            &binding,
            Operation::IosPrepare,
            UDID,
            &normal_device(),
            &identity_worker(),
            &mut transport,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(error.to_string().contains("SSH evidence"), "{error}");
        assert_eq!(transport.commands, 1);
        assert_eq!(transport.uploads, 0);
    }

    #[test]
    fn ios_transport_pin_rejects_driver_use_and_named_file_replacement() {
        let (_temporary, run) = private_run();
        let mut transport = fake_ios(&run);
        let pin = transport.pin().unwrap();
        transport.evidence.known_hosts_sha256 = D.into();
        assert_eq!(
            pin.validate(&transport).unwrap_err().code,
            Code::DeviceChanged
        );

        let config = run.join("held-config");
        let replacement = run.join("replacement-config");
        fs::write(&config, b"first config").unwrap();
        fs::write(&replacement, b"second config").unwrap();
        for path in [&config, &replacement] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let held = HeldTransportFile::open(
            &config,
            1024,
            &sha256(b"first config"),
            "test iOS SSH config",
        )
        .unwrap();
        fs::rename(&replacement, &config).unwrap();
        assert_eq!(held.validate().unwrap_err().code, Code::DeviceChanged);
    }

    #[test]
    fn ios_admission_failure_never_proves_the_entry() {
        let (_temporary, run) = private_run();
        let binding = binding(
            &member("inputs/kloader", 1, 0o755, A),
            &member("inputs/iBSS.raw", 1, 0o644, B),
        );
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = fake_ios(&run);
        transport.fail = true;
        assert_eq!(
            admit_ios_with(
                &mut store,
                &binding,
                Operation::IosPrepare,
                UDID,
                &normal_device(),
                &identity_worker(),
                &mut transport,
            )
            .unwrap_err()
            .code,
            Code::Refused
        );
        let handle = store.start(Operation::IosPrepare).unwrap();
        assert_eq!(
            store.record(handle).unwrap().state,
            entry::EntryState::Preparing
        );
        assert_eq!(transport.uploads, 0);
    }

    #[test]
    fn ios_live_and_provider_identities_must_match_the_same_target() {
        for mismatch in ["ioreg", "platform", "provider"] {
            let (_temporary, run) = private_run();
            let binding = binding(
                &member("inputs/kloader", 1, 0o755, A),
                &member("inputs/iBSS.raw", 1, 0o644, B),
            );
            let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
            let mut transport = fake_ios(&run);
            match mismatch {
                "ioreg" => transport.identity_ecid = "0100000000000000".into(),
                "platform" => transport.build = "13G35".into(),
                "provider" => transport.bound_ecid = "0x1".into(),
                _ => unreachable!(),
            }
            assert_eq!(
                admit_ios_with(
                    &mut store,
                    &binding,
                    Operation::IosPrepare,
                    UDID,
                    &normal_device(),
                    &identity_worker(),
                    &mut transport,
                )
                .unwrap_err()
                .code,
                Code::DeviceChanged
            );
            let handle = store.start(Operation::IosPrepare).unwrap();
            assert_eq!(
                store.record(handle).unwrap().state,
                entry::EntryState::Preparing
            );
        }
    }

    #[test]
    fn ios_identity_stage_requires_exact_inventory_and_upload_receipt() {
        let stage = identity_stage_request(
            "/private/var/root/orchard-p105-identity-12345678123442348234123456789abc",
            "/private/var/root/orchard-p105-identity-12345678123442348234123456789abc/resize-hfs-cli",
            31,
            A,
        );
        for command in [&stage.prepare, &stage.execute] {
            assert!(!command.contains('\n'));
            assert!(command.is_ascii());
            assert!(command.contains("%u %Lp %l"));
            assert!(command.contains(".[!.]*"));
            assert!(command.contains("..?*"));
            assert!(command.contains("exit 70"));
            assert!(command.contains(A));
        }
        assert!(stage.prepare.contains("'0 700 2'"));
        assert!(stage.prepare.contains("seen=0"));
        assert!(stage.prepare.contains("[ \"$seen\" = 0 ]"));
        assert!(stage.execute.contains("'0 700 1 31'"));
        assert!(stage
            .execute
            .contains("exec /private/var/root/orchard-p105-identity-"));
        assert!(stage.execute.find("%u %Lp %l %z").unwrap() < stage.execute.find("exec ").unwrap());

        for failure in ["stage", "receipt"] {
            let (_temporary, run) = private_run();
            let binding = binding(
                &member("inputs/kloader", 1, 0o755, A),
                &member("inputs/iBSS.raw", 1, 0o644, B),
            );
            let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
            let mut transport = fake_ios(&run);
            match failure {
                "stage" => transport.stage_result = Some(b"unsafe\n".to_vec()),
                "receipt" => transport.wrong_upload_receipt = true,
                _ => unreachable!(),
            }
            assert!(admit_ios_with(
                &mut store,
                &binding,
                Operation::IosPrepare,
                UDID,
                &normal_device(),
                &identity_worker(),
                &mut transport,
            )
            .is_err());
            let handle = store.start(Operation::IosPrepare).unwrap();
            assert_eq!(
                store.record(handle).unwrap().state,
                entry::EntryState::Preparing
            );
        }
    }

    #[test]
    fn interrupted_identity_stage_after_mkdir_resumes_as_empty() {
        let (_temporary, run) = private_run();
        let binding = binding(
            &member("inputs/kloader", 1, 0o755, A),
            &member("inputs/iBSS.raw", 1, 0o644, B),
        );
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = fake_ios(&run);
        transport.stage_result = Some(b"empty\n".to_vec());
        admit_ios_with(
            &mut store,
            &binding,
            Operation::IosPrepare,
            UDID,
            &normal_device(),
            &identity_worker(),
            &mut transport,
        )
        .unwrap();
        assert_eq!(transport.uploads, 1);
        let handle = store.start(Operation::IosPrepare).unwrap();
        assert_eq!(
            store.record(handle).unwrap().state,
            entry::EntryState::Ready
        );
    }

    #[test]
    fn locked_normal_usb_identity_must_carry_the_selected_udid() {
        assert!(validate_locked_normal_ios(UDID, &normal_device()).is_ok());
        let mut wrong = normal_device();
        wrong.identity.udid = Some("0000000000000000000000000000000000000000".into());
        assert_eq!(
            validate_locked_normal_ios(UDID, &wrong).unwrap_err().code,
            Code::DeviceChanged
        );
        wrong = normal_device();
        wrong.mode = Mode::Recovery;
        assert_eq!(
            validate_locked_normal_ios(UDID, &wrong).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[derive(Clone)]
    struct TestPins {
        kloader_bytes: u64,
        kloader_sha256: String,
        ibss_bytes: u64,
        ibss_sha256: String,
    }

    impl KdfuPins for TestPins {
        fn kloader(&self) -> (u64, &str) {
            (self.kloader_bytes, &self.kloader_sha256)
        }

        fn ibss(&self) -> (u64, &str) {
            (self.ibss_bytes, &self.ibss_sha256)
        }
    }

    fn material(run: &Path, kloader: &[u8], ibss: &[u8]) -> (KdfuMaterial, TestPins) {
        let root = run.join("materialized");
        let inputs = root.join("inputs");
        fs::create_dir_all(&inputs).unwrap();
        let kloader_path = inputs.join("kloader");
        let ibss_path = inputs.join("iBSS.raw");
        fs::write(&kloader_path, kloader).unwrap();
        fs::write(&ibss_path, ibss).unwrap();
        fs::set_permissions(&kloader_path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&ibss_path, fs::Permissions::from_mode(0o644)).unwrap();
        let pins = TestPins {
            kloader_bytes: kloader.len() as u64,
            kloader_sha256: sha256(kloader),
            ibss_bytes: ibss.len() as u64,
            ibss_sha256: sha256(ibss),
        };
        (
            KdfuMaterial {
                root,
                kloader: Member {
                    path: "inputs/kloader".into(),
                    bytes: pins.kloader_bytes,
                    mode: 0o755,
                    sha256: pins.kloader_sha256.clone(),
                },
                ibss: Member {
                    path: "inputs/iBSS.raw".into(),
                    bytes: pins.ibss_bytes,
                    mode: 0o644,
                    sha256: pins.ibss_sha256.clone(),
                },
            },
            pins,
        )
    }

    #[derive(Default)]
    struct FakeKdfuTransport {
        calls: RefCell<Vec<String>>,
        transition: Option<TransitionOutput>,
        fail_command_at: Option<usize>,
        fail_upload_at: Option<usize>,
        unsafe_stage_metadata: bool,
        commands: usize,
        uploads: usize,
    }

    impl KdfuTransport for FakeKdfuTransport {
        fn command(&mut self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
            assert_eq!(timeout, STAGE_TIMEOUT);
            self.commands += 1;
            self.calls
                .borrow_mut()
                .push(format!("command:{}", self.commands));
            if self.fail_command_at == Some(self.commands) {
                return Err(refused("injected stage or inventory failure"));
            }
            Ok(RemoteOutput {
                stdout: if self.unsafe_stage_metadata && self.commands == 1 {
                    b"unsafe\n".to_vec()
                } else if command.contains("printf 'empty\\n'")
                    && command.contains("printf 'kloader\\n'")
                    && command.contains("printf 'complete\\n'")
                {
                    match self.uploads {
                        0 => b"empty\n".to_vec(),
                        1 => b"kloader\n".to_vec(),
                        _ => b"complete\n".to_vec(),
                    }
                } else {
                    b"ready\n".to_vec()
                },
                stderr: Vec::new(),
            })
        }

        fn upload_exact(
            &mut self,
            path: &str,
            mode: u32,
            bytes: &[u8],
            timeout: Duration,
        ) -> Result<UploadReceipt> {
            assert_eq!(timeout, UPLOAD_TIMEOUT);
            self.uploads += 1;
            self.calls.borrow_mut().push(format!("upload:{mode:o}"));
            if self.fail_upload_at == Some(self.uploads) {
                return Err(refused("injected upload failure"));
            }
            Ok(UploadReceipt {
                path: path.into(),
                bytes: bytes.len() as u64,
                mode,
                sha256: sha256(bytes),
                state: UploadState::Created,
            })
        }

        fn transition(
            &mut self,
            _command: &str,
            marker: &str,
            timeout: Duration,
        ) -> Result<TransitionOutput> {
            assert_eq!(marker, KDFU_MARKER);
            assert_eq!(timeout, TRANSITION_TIMEOUT);
            self.calls.borrow_mut().push("transition".into());
            Ok(self.transition.clone().unwrap_or(TransitionOutput {
                state: TransitionState::Disconnected,
                dispatched: true,
                stdout: format!("{KDFU_MARKER}\n").into_bytes(),
                stderr: Vec::new(),
            }))
        }
    }

    #[derive(Debug)]
    struct TestLockedSession {
        name: &'static str,
        device: Device,
    }

    impl LockedKdfuSession for TestLockedSession {
        fn locked_device(&self) -> &Device {
            &self.device
        }
    }

    fn locked(name: &'static str, device: Device) -> TestLockedSession {
        TestLockedSession { name, device }
    }

    fn kdfu_device() -> Device {
        Device {
            mode: Mode::Dfu,
            system: None,
            location: "0x2110000".into(),
            product: Some("Apple Mobile Device (DFU Mode)".into()),
            identity: Identity {
                chip: Some("8942".into()),
                board_id: Some("0a".into()),
                ecid: Some("000001f5e41c7da8".into()),
                ..Identity::default()
            },
        }
    }

    fn kdfu_fixture() -> (TempDir, PathBuf, RunBinding, KdfuMaterial, TestPins) {
        let (temporary, run) = private_run();
        let (material, pins) = material(&run, b"test kloader", b"test ibss");
        let kloader = member(
            "inputs/kloader",
            pins.kloader_bytes,
            0o755,
            &pins.kloader_sha256,
        );
        let ibss = member("inputs/iBSS.raw", pins.ibss_bytes, 0o644, &pins.ibss_sha256);
        let binding = binding(&kloader, &ibss);
        (temporary, run, binding, material, pins)
    }

    fn kdfu_request(
        binding: &RunBinding,
        material: &KdfuMaterial,
        pins: &TestPins,
    ) -> LinuxKdfuRequest {
        linux_kdfu_request(binding, Operation::LinuxPreflight, D, material, pins).unwrap()
    }

    fn persist_test_progress(
        run: &Path,
        request: &LinuxKdfuRequest,
        trace: &KdfuTrace,
        previous: Option<&str>,
    ) -> String {
        persist_progress_receipt(run, Operation::LinuxPreflight, D, request, trace, previous)
            .unwrap()
    }

    #[test]
    fn linux_kdfu_dispatches_once_and_resume_only_reobserves() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        let ready = enter_linux_kdfu_with(
            &mut store,
            &binding,
            Operation::LinuxPreflight,
            D,
            &run,
            &material,
            pins.clone(),
            &mut transport,
            |timeout| {
                assert_eq!(timeout, KDFU_OBSERVE_TIMEOUT);
                Ok(locked("locked-session", kdfu_device()))
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(ready.session.name, "locked-session");
        assert_eq!(ready.observation.ecid, "000001f5e41c7da8");
        assert_eq!(
            transport.calls.into_inner(),
            [
                "command:1",
                "upload:700",
                "command:2",
                "upload:600",
                "command:3",
                "transition"
            ]
        );

        let mut no_replay = FakeKdfuTransport {
            fail_upload_at: Some(1),
            ..Default::default()
        };
        let resumed = enter_linux_kdfu_with(
            &mut store,
            &binding,
            Operation::LinuxPreflight,
            D,
            &run,
            &material,
            pins,
            &mut no_replay,
            |_| Ok(locked("resumed-session", kdfu_device())),
            |_| {},
        )
        .unwrap();
        assert_eq!(resumed.evidence_sha256, ready.evidence_sha256);
        assert!(no_replay.calls.into_inner().is_empty());
    }

    #[test]
    fn safe_staging_prefix_resumes_after_the_entry_ledger_reopens() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let request = kdfu_request(&binding, &material, &pins);
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbss, &request.sha256)
                .unwrap(),
            CallDisposition::Dispatch
        );
        let mut trace = KdfuTrace::intent();
        let intent = persist_test_progress(&run, &request, &trace, None);
        trace.boundary = KdfuBoundary::StageCreated;
        persist_test_progress(&run, &request, &trace, Some(&intent));
        drop(store);

        let mut reopened = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        let ready = enter_linux_kdfu_with(
            &mut reopened,
            &binding,
            Operation::LinuxPreflight,
            D,
            &run,
            &material,
            pins,
            &mut transport,
            |_| Ok(locked("resumed", kdfu_device())),
            |_| {},
        )
        .unwrap();
        assert_eq!(ready.session.name, "resumed");
        assert_eq!(
            transport
                .calls
                .into_inner()
                .iter()
                .filter(|call| call.as_str() == "transition")
                .count(),
            1
        );
        let handle = reopened.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            reopened.record(handle).unwrap().calls[0].state,
            entry::CallState::Observed
        );
    }

    #[test]
    fn durable_target_receipt_reopens_without_an_ios_transport_or_replay() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let request = kdfu_request(&binding, &material, &pins);
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbss, &request.sha256)
            .unwrap();
        let kloader = reused_upload(&request.remote_kloader, 0o700, &request.kloader);
        let ibss = reused_upload(&request.remote_ibss, 0o600, &request.ibss);
        persist_success_receipt(
            &run,
            Operation::LinuxPreflight,
            D,
            &request.sha256,
            kloader,
            ibss,
            KdfuTransitionEvidence {
                state: "disconnected".into(),
                dispatched: true,
                marker_observed: true,
                stdout_sha256: sha256(format!("{KDFU_MARKER}\n").as_bytes()),
                stderr_sha256: B.into(),
            },
            validate_kdfu_device(target_ecid(&binding).unwrap(), &kdfu_device()).unwrap(),
        )
        .unwrap();
        drop(store);

        let mut reopened = entry::Store::open_or_create(&run, &binding).unwrap();
        let ready = resume_linux_kdfu_with(
            &mut reopened,
            &binding,
            Operation::LinuxPreflight,
            &run,
            &material,
            pins,
            |expected| {
                assert_eq!(expected.location, "0x2110000");
                Ok(locked("direct-kdfu-resume", kdfu_device()))
            },
        )
        .unwrap();
        assert_eq!(ready.session.name, "direct-kdfu-resume");
        let handle = reopened.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            reopened.record(handle).unwrap().calls[0].state,
            entry::CallState::Observed
        );
    }

    #[test]
    fn transition_armed_prefix_never_replays_kloader() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let request = kdfu_request(&binding, &material, &pins);
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbss, &request.sha256)
            .unwrap();
        let mut trace = KdfuTrace::intent();
        let mut previous = persist_test_progress(&run, &request, &trace, None);
        for boundary in &KDFU_PROGRESS_BOUNDARIES[1..] {
            if *boundary >= KdfuBoundary::KloaderUploaded {
                trace.kloader_upload = Some(reused_upload(
                    &request.remote_kloader,
                    0o700,
                    &request.kloader,
                ));
            }
            if *boundary >= KdfuBoundary::IbssUploaded {
                trace.ibss_upload = Some(reused_upload(&request.remote_ibss, 0o600, &request.ibss));
            }
            trace.boundary = *boundary;
            previous = persist_test_progress(&run, &request, &trace, Some(&previous));
        }
        fs::remove_file(run.join(progress_receipt_name(
            Operation::LinuxPreflight,
            KdfuBoundary::TransitionArmed,
        )))
        .unwrap();
        drop(store);

        let mut reopened = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        let observed = RefCell::new(false);
        assert_eq!(
            enter_linux_kdfu_with(
                &mut reopened,
                &binding,
                Operation::LinuxPreflight,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| {
                    *observed.borrow_mut() = true;
                    Ok(locked("unexpected", kdfu_device()))
                },
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        assert!(!*observed.borrow());
        assert!(transport.calls.into_inner().is_empty());
    }

    #[test]
    fn older_progress_anchor_never_reopens_a_safe_dispatch_prefix() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let request = kdfu_request(&binding, &material, &pins);
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbss, &request.sha256)
            .unwrap();
        let mut trace = KdfuTrace::intent();
        let mut previous = persist_test_progress(&run, &request, &trace, None);
        let mut older_anchor = None;
        for boundary in &KDFU_PROGRESS_BOUNDARIES[1..] {
            if *boundary >= KdfuBoundary::KloaderUploaded {
                trace.kloader_upload = Some(reused_upload(
                    &request.remote_kloader,
                    0o700,
                    &request.kloader,
                ));
            }
            if *boundary >= KdfuBoundary::IbssUploaded {
                trace.ibss_upload = Some(reused_upload(&request.remote_ibss, 0o600, &request.ibss));
            }
            trace.boundary = *boundary;
            previous = persist_test_progress(&run, &request, &trace, Some(&previous));
            if *boundary == KdfuBoundary::CompleteInventoryVerified {
                older_anchor = Some(
                    fs::read(run.join(progress_anchor_name(Operation::LinuxPreflight))).unwrap(),
                );
            }
        }
        fs::write(
            run.join(progress_anchor_name(Operation::LinuxPreflight)),
            older_anchor.unwrap(),
        )
        .unwrap();
        drop(store);

        let mut reopened = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        let error = enter_linux_kdfu_with(
            &mut reopened,
            &binding,
            Operation::LinuxPreflight,
            D,
            &run,
            &material,
            pins,
            &mut transport,
            |_| Ok(locked("unexpected", kdfu_device())),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert!(error.to_string().contains("high-water anchor"), "{error}");
        assert!(transport.calls.into_inner().is_empty());
    }

    #[test]
    fn post_intent_failure_is_durably_inspection_required() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport {
            transition: Some(TransitionOutput {
                state: TransitionState::InspectionRequired,
                dispatched: false,
                stdout: Vec::new(),
                stderr: b"failed".to_vec(),
            }),
            ..Default::default()
        };
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::LinuxApply,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| Ok(locked("unused", kdfu_device())),
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::Refused
        );
        let handle = store.start(Operation::LinuxApply).unwrap();
        let record = store.record(handle).unwrap();
        assert_eq!(record.state, entry::EntryState::InspectionRequired);
        assert_eq!(record.calls[0].state, entry::CallState::InspectionRequired);
    }

    fn inspection(run: &Path, operation: Operation) -> KdfuInspectionReceipt {
        let bytes = read_receipt(run, &inspection_receipt_name(operation)).unwrap();
        decode_receipt(&bytes, "test Linux kDFU inspection").unwrap()
    }

    #[test]
    fn stage_and_each_upload_failure_keep_the_exact_completed_boundary() {
        let cases = [
            (Some(1), None, KdfuBoundary::IntentPersisted),
            (None, Some(1), KdfuBoundary::StageCreated),
            (None, Some(2), KdfuBoundary::KloaderInventoryVerified),
        ];
        for (fail_command_at, fail_upload_at, boundary) in cases {
            let (_temporary, run, binding, material, pins) = kdfu_fixture();
            let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
            let mut transport = FakeKdfuTransport {
                fail_command_at,
                fail_upload_at,
                ..Default::default()
            };
            assert_eq!(
                enter_linux_kdfu_with(
                    &mut store,
                    &binding,
                    Operation::LinuxPreflight,
                    D,
                    &run,
                    &material,
                    pins,
                    &mut transport,
                    |_| Ok(locked("unused", kdfu_device())),
                    |_| {},
                )
                .unwrap_err()
                .code,
                Code::Refused
            );
            let receipt = inspection(&run, Operation::LinuxPreflight);
            assert_eq!(receipt.last_completed_boundary, boundary);
            let handle = store.start(Operation::LinuxPreflight).unwrap();
            assert_eq!(
                store.record(handle).unwrap().state,
                entry::EntryState::InspectionRequired
            );
        }
    }

    #[test]
    fn unsafe_reused_stage_metadata_is_durably_rejected() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport {
            unsafe_stage_metadata: true,
            ..Default::default()
        };
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::LinuxPreflight,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| Ok(locked("unused", kdfu_device())),
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::Refused
        );
        let receipt = inspection(&run, Operation::LinuxPreflight);
        assert_eq!(
            receipt.last_completed_boundary,
            KdfuBoundary::IntentPersisted
        );
    }

    #[test]
    fn observer_timeout_retains_transition_and_upload_evidence() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        assert_eq!(
            enter_linux_kdfu_with::<TestLockedSession>(
                &mut store,
                &binding,
                Operation::LinuxApply,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| Err(Error::new(
                    Code::Timeout,
                    "injected kDFU observation timeout"
                )),
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::Timeout
        );
        let receipt = inspection(&run, Operation::LinuxApply);
        assert_eq!(
            receipt.last_completed_boundary,
            KdfuBoundary::TransitionSubmitted
        );
        assert!(receipt.kloader_upload.is_some());
        assert!(receipt.ibss_upload.is_some());
        assert!(receipt.transition.is_some());
        assert!(receipt.observed_device.is_none());
    }

    #[test]
    fn observe_call_persistence_failure_reopens_as_inspection() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::LinuxApply,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| Ok(locked("observed", kdfu_device())),
                |store| {
                    store.fail_next_persist_at(entry::PersistStage::TempFsync);
                },
            )
            .unwrap_err()
            .code,
            Code::Io
        );
        assert!(run
            .join(success_receipt_name(Operation::LinuxApply))
            .is_file());
        assert!(run
            .join(inspection_receipt_name(Operation::LinuxApply))
            .is_file());
        drop(store);
        let mut reopened = entry::Store::open_or_create(&run, &binding).unwrap();
        let handle = reopened.start(Operation::LinuxApply).unwrap();
        assert_eq!(
            reopened.record(handle).unwrap().state,
            entry::EntryState::InspectionRequired
        );
    }

    #[test]
    fn wrong_target_during_observed_resume_is_durably_blocked() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        enter_linux_kdfu_with(
            &mut store,
            &binding,
            Operation::LinuxPreflight,
            D,
            &run,
            &material,
            pins.clone(),
            &mut transport,
            |_| Ok(locked("first", kdfu_device())),
            |_| {},
        )
        .unwrap();
        let mut wrong = kdfu_device();
        wrong.identity.ecid = Some("0000000000000001".into());
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::LinuxPreflight,
                D,
                &run,
                &material,
                pins,
                &mut FakeKdfuTransport::default(),
                |_| Ok(locked("wrong", wrong)),
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        let receipt = inspection(&run, Operation::LinuxPreflight);
        assert_eq!(
            receipt.last_completed_boundary,
            KdfuBoundary::ReceiptPersisted
        );
        assert_eq!(
            receipt
                .observed_device
                .expect("wrong target public evidence")
                .ecid
                .as_deref(),
            Some("0000000000000001")
        );
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            store.record(handle).unwrap().state,
            entry::EntryState::InspectionRequired
        );
    }

    #[test]
    fn changed_success_receipt_blocks_resume_before_usb_observation() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        enter_linux_kdfu_with(
            &mut store,
            &binding,
            Operation::LinuxPreflight,
            D,
            &run,
            &material,
            pins.clone(),
            &mut transport,
            |_| Ok(locked("first", kdfu_device())),
            |_| {},
        )
        .unwrap();
        let path = run.join(success_receipt_name(Operation::LinuxPreflight));
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, bytes).unwrap();
        let observed = RefCell::new(false);
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::LinuxPreflight,
                D,
                &run,
                &material,
                pins,
                &mut FakeKdfuTransport::default(),
                |_| {
                    *observed.borrow_mut() = true;
                    Ok(locked("unexpected", kdfu_device()))
                },
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::Format
        );
        assert!(!*observed.borrow());
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            store.record(handle).unwrap().state,
            entry::EntryState::InspectionRequired
        );
    }

    #[test]
    fn receipt_retry_repairs_the_exact_interrupted_publication_link() {
        let (_temporary, run) = private_run();
        let name = "linux-kdfu-linux-preflight-observation.json";
        let bytes = b"exact receipt bytes";
        let temporary = run.join(format!(".{name}.123.4.tmp"));
        let target = run.join(name);
        fs::write(&temporary, bytes).unwrap();
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&temporary, &target).unwrap();
        assert_eq!(fs::metadata(&target).unwrap().nlink(), 2);

        persist_receipt(&run, name, bytes).unwrap();

        assert!(!temporary.exists());
        assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
        assert_eq!(fs::read(&target).unwrap(), bytes);

        let unexplained = run.join("unexplained-link");
        fs::hard_link(&target, &unexplained).unwrap();
        assert_eq!(
            persist_receipt(&run, name, bytes).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn wrong_target_after_submission_is_durably_blocked() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        let mut wrong = kdfu_device();
        wrong.identity.ecid = Some("0000000000000001".into());
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::OrchardInstall,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| Ok(locked("wrong", wrong)),
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        let handle = store.start(Operation::OrchardInstall).unwrap();
        assert_eq!(
            store.record(handle).unwrap().state,
            entry::EntryState::InspectionRequired
        );
    }

    #[test]
    fn unsafe_materialized_input_fails_before_the_call_intent() {
        let (_temporary, run, binding, material, pins) = kdfu_fixture();
        let original = material.root.join("inputs/iBSS.raw");
        fs::remove_file(&original).unwrap();
        let replacement = material.root.join("inputs/replacement");
        fs::write(&replacement, b"test ibss").unwrap();
        symlink(&replacement, &original).unwrap();
        let mut store = entry::Store::open_or_create(&run, &binding).unwrap();
        let mut transport = FakeKdfuTransport::default();
        assert_eq!(
            enter_linux_kdfu_with(
                &mut store,
                &binding,
                Operation::LinuxPreflight,
                D,
                &run,
                &material,
                pins,
                &mut transport,
                |_| Ok(locked("unused", kdfu_device())),
                |_| {},
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        assert!(store.record(handle).unwrap().calls.is_empty());
        assert!(transport.calls.into_inner().is_empty());
    }

    #[test]
    fn kdfu_identity_requires_exact_unmarked_p105_dfu() {
        let binding = binding(
            &member("inputs/kloader", 1, 0o755, A),
            &member("inputs/iBSS.raw", 1, 0o644, B),
        );
        let ecid = target_ecid(&binding).unwrap();
        assert!(validate_kdfu_device(ecid, &kdfu_device()).is_ok());
        let mut changed = kdfu_device();
        changed.identity.pwned = Some("checkm8".into());
        assert_eq!(
            validate_kdfu_device(ecid, &changed).unwrap_err().code,
            Code::DeviceChanged
        );
        changed = kdfu_device();
        changed.identity.board_id = Some("08".into());
        assert_eq!(
            validate_kdfu_device(ecid, &changed).unwrap_err().code,
            Code::DeviceChanged
        );
        changed = kdfu_device();
        changed.system = Some(System::Recovery);
        assert_eq!(
            validate_kdfu_device(ecid, &changed).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn kdfu_shell_contract_is_printable_and_checks_exact_inventory() {
        let (_temporary, _run, binding, material, pins) = kdfu_fixture();
        let request =
            linux_kdfu_request(&binding, Operation::LinuxPreflight, D, &material, &pins).unwrap();
        for command in [
            &request.stage_command,
            &request.kloader_inventory_command,
            &request.complete_inventory_command,
            &request.command,
        ] {
            assert!(command.bytes().all(|byte| (0x20..=0x7e).contains(&byte)));
            assert!(command.contains("/usr/bin/stat -f"));
        }
        assert!(request.stage_command.contains("if [ ! -e"));
        assert!(request.stage_command.contains("printf 'empty\\n'"));
        assert!(request.stage_command.contains("printf 'kloader\\n'"));
        assert!(request.stage_command.contains("printf 'complete\\n'"));
        assert!(request.kloader_inventory_command.contains("test \"$p\" ="));
        assert!(request
            .complete_inventory_command
            .contains("case \"$p\" in"));
        assert!(request.command.contains(KDFU_MARKER));
        assert!(!request.command.contains("printf 'ready\\n'"));
    }

    #[derive(Default)]
    struct MarkerRunner {
        command: Option<String>,
    }

    impl SshCommandRunner for MarkerRunner {
        fn capture(
            &mut self,
            argv: &[OsString],
            _input: &[u8],
            _timeout: Duration,
            _stdout_limit: usize,
            _stderr_limit: usize,
        ) -> std::io::Result<CapturedCommand> {
            self.command = argv
                .last()
                .and_then(|value| value.to_str())
                .map(str::to_owned);
            Ok(CapturedCommand {
                status: CapturedStatus::Exited(255),
                stdout: format!("{KDFU_MARKER}\n").into_bytes(),
                stderr: Vec::new(),
            })
        }
    }

    #[test]
    fn kdfu_transition_command_reaches_the_exact_marker_parser() {
        let (temporary, run, binding, material, pins) = kdfu_fixture();
        let request =
            linux_kdfu_request(&binding, Operation::LinuxPreflight, D, &material, &pins).unwrap();
        let orchard = temporary.path().join("orchard");
        fs::write(&orchard, b"fixture").unwrap();
        fs::set_permissions(&orchard, fs::Permissions::from_mode(0o700)).unwrap();
        let transport =
            SshTransport::ios(&run, target_ecid(&binding).unwrap(), UDID, &orchard).unwrap();
        fs::write(
            &transport.known_hosts,
            format!("{} ssh-ed25519 {}\n", transport.alias, "A".repeat(68)),
        )
        .unwrap();
        fs::set_permissions(&transport.known_hosts, fs::Permissions::from_mode(0o600)).unwrap();
        let mut runner = MarkerRunner::default();
        let output = transport
            .transition_with(
                &request.command,
                KDFU_MARKER,
                TRANSITION_TIMEOUT,
                &mut runner,
            )
            .unwrap();
        assert!(output.dispatched);
        assert_eq!(output.state, TransitionState::Disconnected);
        assert_eq!(runner.command.as_deref(), Some(request.command.as_str()));
    }
}
