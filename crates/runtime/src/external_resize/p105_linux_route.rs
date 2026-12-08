//! Receipt-bound P105 Linux recovery entry.
//!
//! The route builds every byte from journal-retained Orchard release
//! receipts before it sends anything. After kDFU entry, serial identity and
//! the install receiver independently prove the target and boot UUID. Only
//! then may the host learn the recovery Dropbear key.

use super::entry::{self, CallDisposition, EntryAction, LinuxSessionEvidence, ProvedIdentity};
use super::journal::{
    self, ContentReceipt, LinuxRouteBinding, MemberReceipt, Operation, ReleaseBinding, RunBinding,
    TargetBinding,
};
use super::transaction_keys::TransactionKeys;
use super::transport::{SshTransport, TransportEvidence};
use crate::exec::{Executor, ReleaseSnapshot};
use base64::Engine;
use orchard_boards::install_env::{self, BootFiles};
use orchard_boards::release::{self, Receipt};
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::select::Selector;
use orchard_device::session::Session as DeviceSession;
use orchard_usb::install::{Info, Phase};
use orchard_usb::{Device, Host, Mode, System};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
#[cfg(test)]
use std::fs::OpenOptions;
#[cfg(test)]
use std::io::Read;
#[cfg(test)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

const BOARD: &str = "p105";
const HARDWARE_MODEL: &str = "p105ap";
const PRODUCT: &str = "iPad2,5";
const IOS_BUILD: &str = "13G36";
const CAPACITY_BYTES: u64 = 64_000_000_000;
const DEVICETREE: &str = "s5l8942x-p105.dtb";
const OBSERVE_WAIT: Duration = Duration::from_secs(180);
const OBSERVATIONS: usize = 1_200;
const LINUX_WAIT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteEvidence {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedReceiptEvidence {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadEvidence {
    /// The journal's canonical digest over the retained roles.
    pub retained_boot_payload_sha256: String,
    /// The digest of the exact packed m1n1 image sent through iBEC.
    pub boot_payload_sha256: String,
    pub boot_payload_bytes: u64,
    pub kernel: ByteEvidence,
    pub initrd: ByteEvidence,
    pub devicetree: ByteEvidence,
    pub storage_fence: ByteEvidence,
    pub authorized_keys: ByteEvidence,
    pub m1n1: ByteEvidence,
    pub receipts: RetainedReceiptEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    payload: Vec<u8>,
    evidence: PayloadEvidence,
}

/// Every public Orchard release input needed by the P105 Linux route. The
/// value is created before transaction keys exist, then consumed by
/// [`bind_transaction`] without further release or network access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRoute {
    target: TargetBinding,
    name: String,
    orchard_repository: String,
    orchard_revision: String,
    index: ContentReceipt,
    release: ContentReceipt,
    platform_layer: ContentReceipt,
    install_tools: ContentReceipt,
    m1n1: ContentReceipt,
    m1n1_revision: String,
    m1n1_source_key: String,
    devicetree: MemberReceipt,
    storage_fence: MemberReceipt,
}

impl Prepared {
    pub fn evidence(&self) -> &PayloadEvidence {
        &self.evidence
    }
}

#[derive(Debug, Clone)]
pub struct ObservedReceiver {
    pub device: Device,
    pub info: Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedReceiver {
    pub receiver_ecid: String,
    pub ecid_value: u64,
    pub receiver_board: String,
    pub boot_id: String,
    pub protocol: u64,
    pub phase: Phase,
    pub plan_sha256: Option<String>,
    pub usb_location: String,
    pub usb_interface: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SshAdmissionEvidence {
    pub alias: String,
    pub host_key_blob_sha256: String,
    pub ssh_config_sha256: String,
    pub known_hosts_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub receiver_ecid: String,
    pub receiver_board: String,
    pub boot_id: String,
    pub protocol: u64,
    pub phase: Phase,
    pub plan_sha256: Option<String>,
    pub usb_location: String,
    pub usb_interface: String,
    pub ssh_alias: String,
    pub host_key_blob_sha256: String,
    pub ssh_config_sha256: String,
    pub known_hosts_sha256: String,
    pub payload: PayloadEvidence,
}

impl Ready {
    /// Exact receiver, packed payload and post-admission transport facts used
    /// by the one canonical Linux identity derivation.
    pub fn identity_evidence(&self) -> LinuxSessionEvidence {
        LinuxSessionEvidence {
            boot_id: self.boot_id.clone(),
            receiver_protocol: self.protocol,
            receiver_board: self.receiver_board.clone(),
            receiver_ecid: self.receiver_ecid.clone(),
            usb_location: self.usb_location.clone(),
            interface: self.usb_interface.clone(),
            ssh_alias: self.ssh_alias.clone(),
            retained_boot_payload_sha256: self.payload.retained_boot_payload_sha256.clone(),
            boot_payload_sha256: self.payload.boot_payload_sha256.clone(),
            host_key_blob_sha256: self.host_key_blob_sha256.clone(),
            ssh_config_sha256: self.ssh_config_sha256.clone(),
            known_hosts_sha256: self.known_hosts_sha256.clone(),
        }
    }
}

/// A receiver which has been reproved after SSH admission and reduced to the
/// canonical durable identity accepted by the entry ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entered {
    pub ready: Ready,
    pub proof: ProvedIdentity,
}

struct SessionOwner<S> {
    session: S,
}

/// One proved Linux recovery SSH session and the target lock which selected
/// its receiver. Keeping the device session inside this opaque value prevents
/// another workflow from acquiring the port while the resize driver uses SSH.
pub struct AdmittedLinuxSession {
    transport: SshTransport,
    ready: Ready,
    proof: ProvedIdentity,
    owner: SessionOwner<DeviceSession<Host>>,
}

impl std::fmt::Debug for AdmittedLinuxSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmittedLinuxSession")
            .field("transport", &self.transport)
            .field("ready", &self.ready)
            .field("proof", &self.proof)
            .finish_non_exhaustive()
    }
}

impl AdmittedLinuxSession {
    pub(crate) fn with_transport<T>(&mut self, work: impl FnOnce(&SshTransport) -> Result<T>) -> Result<T> {
        self.check_device()?;
        let expected = self.ready.identity_evidence();
        let check = |transport: &SshTransport| -> Result<()> {
            let actual = transport.evidence()?;
            if actual.alias != expected.ssh_alias || actual.config_sha256 != expected.ssh_config_sha256
                || actual.known_hosts_sha256 != expected.known_hosts_sha256
                || actual.host_key_blob_sha256 != expected.host_key_blob_sha256
            {
                return Err(changed("the admitted Linux recovery transport changed"));
            }
            Ok(())
        };
        check(&self.transport)?;
        let result = work(&self.transport);
        check(&self.transport)?;
        result
    }

    pub fn transport(&self) -> &SshTransport {
        &self.transport
    }

    pub fn ready(&self) -> &Ready {
        &self.ready
    }

    pub fn proof(&self) -> &ProvedIdentity {
        &self.proof
    }

    /// Reproves that the target-locked device remains connected in the mode
    /// retained by this session.
    pub fn check_device(&mut self) -> Result<&Device> {
        self.owner.session.check()
    }
}

/// Injectable boundary around receiver discovery, USB network lookup and SSH
/// admission. Production uses [`enter_and_admit`]; tests use this boundary
/// without touching USB or a host key store.
trait RouteIo {
    fn observe_receiver(&mut self, remaining: Duration) -> Result<Option<ObservedReceiver>>;
    fn resolve_interface(&mut self, device: &Device) -> Result<Option<String>>;
    fn admit_ssh(&mut self, receiver: &ValidatedReceiver) -> Result<SshAdmissionEvidence>;
    fn take_admitted_transport(&mut self) -> Option<SshTransport> {
        None
    }
    fn retry(&mut self, _remaining: Duration) {}
}

/// Resolves and authenticates every retained role needed by the P105 Linux
/// route. The returned binding can be joined to the independently prepared
/// native route before the journal is created.
pub fn bind(
    executor: &Executor,
    target: &TargetBinding,
    release_binding: &ReleaseBinding,
    index: &Receipt,
    keys: &TransactionKeys,
) -> Result<LinuxRouteBinding> {
    let public = resolve_public(executor, target, release_binding, index)?;
    bind_transaction(&public, target, keys)
}

/// Requires the public route to be the same release snapshot retained by the
/// prepared driver before transaction keys or materialization exist.
pub fn require_snapshot(public: &PublicRoute, snapshot: &ReleaseSnapshot) -> Result<()> {
    require_receipt(&snapshot.index, &public.index, "Orchard ARM index")?;
    require_receipt(
        &snapshot.selected,
        &public.release,
        "selected Orchard ARM release",
    )?;
    let platform = snapshot
        .release
        .platform_for(BOARD)
        .ok_or_else(|| format_error("the resolved ARM release does not cover p105"))?;
    require_receipt(
        &platform.layer,
        &public.platform_layer,
        "P105 platform layer",
    )?;
    require_receipt(
        &snapshot.release.install_tools,
        &public.install_tools,
        "P105 install tools",
    )?;
    let m1n1 = snapshot
        .release
        .m1n1
        .as_ref()
        .ok_or_else(|| format_error("the resolved ARM release has no m1n1"))?;
    require_receipt(m1n1, &public.m1n1, "P105 m1n1")
}

/// Resolves every public role and authenticates its build from the pinned
/// release alone, before creating transaction keys or private material.
pub fn resolve_public(
    executor: &Executor,
    target: &TargetBinding,
    release_binding: &ReleaseBinding,
    index: &Receipt,
) -> Result<PublicRoute> {
    qualified_target(target)?;
    if !valid_revision(&release_binding.orchard_recovery_revision)
        || !valid_sha(&release_binding.storage_fence_sha256)
    {
        return Err(format_error(
            "the retained Orchard recovery release identity is invalid",
        ));
    }
    let index = content_binding(index, "Orchard ARM index")?;
    let index_bytes = read_receipt(executor, &index, "Orchard ARM index")?;
    let selected = release::parse_index_arm(
        text(&index_bytes, "Orchard ARM index")?,
        release::base_of(&index.url),
    )?;
    let release_receipt = content_binding(&selected, "Orchard ARM release")?;
    let release_bytes = read_receipt(executor, &release_receipt, "Orchard ARM release")?;
    let released = release::parse_release(
        text(&release_bytes, "Orchard ARM release")?,
        release::base_of(&release_receipt.url),
    )?;
    let platform = released
        .platform_for(BOARD)
        .ok_or_else(|| format_error("the retained ARM release has no platform for p105"))?;
    let platform_layer = content_binding(&platform.layer, "P105 platform layer")?;
    let install_tools = content_binding(&released.install_tools, "P105 install tools")?;
    let released_m1n1 = released
        .m1n1
        .as_ref()
        .ok_or_else(|| format_error("the retained ARM release has no m1n1 loader"))?;
    let m1n1 = content_binding(released_m1n1, "P105 m1n1")?;

    let layer_bytes = read_receipt(executor, &platform_layer, "P105 platform layer")?;
    let tools_bytes = read_receipt(executor, &install_tools, "P105 install tools")?;
    let m1n1_bytes = read_receipt(executor, &m1n1, "P105 m1n1")?;
    if !orchard_formats::m1n1::is_macho_arm(&m1n1_bytes) {
        return Err(format_error(
            "the retained P105 m1n1 is not a clean ARMv7 Mach-O loader",
        ));
    }

    let boot = install_env::boot_files(&layer_bytes, DEVICETREE)?;
    let (storage_fence, source) = install_env::p105_resize_tools(&tools_bytes)?;
    if source.schema != 1
        || source.orchard_revision != release_binding.orchard_recovery_revision
        || source.layers.get(&platform.name) != Some(&platform_layer.sha256)
        || !valid_revision(&source.m1n1.revision)
        || !valid_sha(&source.m1n1.key)
        || source.m1n1.sha256 != m1n1.sha256
    {
        return Err(changed(
            "the ARMv7 recovery build, platform layer or m1n1 differs from its release provenance",
        ));
    }

    if sha256(&storage_fence) != release_binding.storage_fence_sha256 {
        return Err(changed(
            "the released P105 storage fence differs from the resize release",
        ));
    }

    Ok(PublicRoute {
        target: target.clone(),
        name: "p105-resize-linux".into(),
        orchard_repository: "OrchardLinux/orchard".into(),
        orchard_revision: source.orchard_revision,
        index,
        release: release_receipt,
        platform_layer,
        install_tools,
        m1n1,
        m1n1_revision: source.m1n1.revision,
        m1n1_source_key: source.m1n1.key,
        devicetree: member_binding("boot/p105.dtb", 0o644, &boot.tree),
        storage_fence: member_binding("install/storage-fence", 0o755, &storage_fence),
    })
}

/// Joins a fully verified public route to this run's recovery key. The call
/// performs no release resolution or network access.
pub fn bind_transaction(
    public: &PublicRoute,
    target: &TargetBinding,
    keys: &TransactionKeys,
) -> Result<LinuxRouteBinding> {
    qualified_target(target)?;
    if public.target != *target {
        return Err(changed(
            "the P105 Linux public route belongs to a different target",
        ));
    }
    let key_blob_sha256 = transaction_key_blob_sha256(&keys.linux_authorized_line)?;
    if sha256(keys.linux_authorized_line.as_bytes()) != keys.linux_authorized_sha256
        || key_blob_sha256 != keys.client_public.blob_sha256
    {
        return Err(changed(
            "the Linux recovery key differs from the transaction public key",
        ));
    }

    let mut binding = LinuxRouteBinding {
        name: public.name.clone(),
        orchard_repository: public.orchard_repository.clone(),
        orchard_revision: public.orchard_revision.clone(),
        index: public.index.clone(),
        release: public.release.clone(),
        platform_layer: public.platform_layer.clone(),
        install_tools: public.install_tools.clone(),
        m1n1: public.m1n1.clone(),
        m1n1_revision: public.m1n1_revision.clone(),
        m1n1_source_key: public.m1n1_source_key.clone(),
        devicetree: public.devicetree.clone(),
        storage_fence: public.storage_fence.clone(),
        authorized_keys: member_binding(
            "install/authorized_keys",
            0o600,
            keys.linux_authorized_line.as_bytes(),
        ),
        authorized_key_blob_sha256: key_blob_sha256,
        boot_payload_sha256: String::new(),
    };
    binding.boot_payload_sha256 = journal::linux_route_boot_payload_sha256(target, &binding)?;
    Ok(binding)
}

/// Recreates the P105 ARMv7 install image solely from retained release
/// receipts and the transaction public key.
pub fn prepare(
    executor: &Executor,
    binding: &RunBinding,
    keys: &TransactionKeys,
) -> Result<Prepared> {
    let target_ecid = qualified_target(&binding.target)?;
    let linux = &binding.routes.linux;
    if linux.name != "p105-resize-linux"
        || linux.orchard_repository != "OrchardLinux/orchard"
        || !valid_revision(&linux.orchard_revision)
        || !valid_revision(&linux.m1n1_revision)
        || !valid_sha(&linux.m1n1_source_key)
        || keys.run_id != binding.run_id
        || keys.client_public.blob_sha256 != linux.authorized_key_blob_sha256
        || keys.linux_authorized_sha256 != linux.authorized_keys.sha256
    {
        return Err(changed("the P105 Linux route or transaction key changed"));
    }
    require_member(
        &linux.devicetree,
        "boot/p105.dtb",
        0o644,
        "P105 device tree",
    )?;
    require_member(
        &linux.storage_fence,
        "install/storage-fence",
        0o755,
        "P105 storage fence",
    )?;
    require_member(
        &linux.authorized_keys,
        "install/authorized_keys",
        0o600,
        "P105 recovery authorized keys",
    )?;
    let retained_digest = journal::linux_boot_payload_sha256(binding)?;
    if linux.boot_payload_sha256 != retained_digest {
        return Err(changed(
            "the P105 Linux payload digest differs from its retained receipts",
        ));
    }

    let index = read_receipt(executor, &linux.index, "Orchard ARM index")?;
    let index_text = text(&index, "Orchard ARM index")?;
    let selected = release::parse_index_arm(index_text, release::base_of(&linux.index.url))?;
    require_receipt(
        &selected,
        &linux.release,
        "ARM release selected by the retained index",
    )?;

    let release_bytes = read_receipt(executor, &linux.release, "Orchard ARM release")?;
    let release_text = text(&release_bytes, "Orchard ARM release")?;
    let release = release::parse_release(release_text, release::base_of(&linux.release.url))?;
    let platform = release
        .platform_for(BOARD)
        .ok_or_else(|| format_error("the retained ARM release has no platform for p105"))?;
    require_receipt(
        &platform.layer,
        &linux.platform_layer,
        "P105 platform layer selected by the retained release",
    )?;
    require_receipt(
        &release.install_tools,
        &linux.install_tools,
        "install tools selected by the retained release",
    )?;
    let released_m1n1 = release
        .m1n1
        .as_ref()
        .ok_or_else(|| format_error("the retained ARM release has no m1n1 loader"))?;
    require_receipt(
        released_m1n1,
        &linux.m1n1,
        "m1n1 selected by the retained release",
    )?;

    let layer = read_receipt(executor, &linux.platform_layer, "P105 platform layer")?;
    let install_tools = read_receipt(executor, &linux.install_tools, "P105 install tools")?;
    let m1n1 = read_receipt(executor, &linux.m1n1, "P105 m1n1")?;
    if !orchard_formats::m1n1::is_macho_arm(&m1n1) {
        return Err(format_error(
            "the retained P105 m1n1 is not a clean ARMv7 Mach-O loader",
        ));
    }
    let boot = install_env::boot_files(&layer, DEVICETREE)?;
    require_member_bytes(&linux.devicetree, &boot.tree, "P105 device tree")?;

    let add_on = install_env::p105_resize_add_on_evidence(
        &install_tools,
        &install_env::Device {
            ecid: target_ecid,
            disk_file: false,
        },
        &keys.linux_authorized_line,
    )?;
    require_member_bytes(
        &linux.storage_fence,
        &add_on.storage_fence,
        "P105 storage fence",
    )?;
    require_member_bytes(
        &linux.authorized_keys,
        &add_on.authorized_keys,
        "P105 recovery authorized keys",
    )?;
    let payload = install_env::payload(&m1n1, None, &boot, &add_on.archive)?;
    let evidence = payload_evidence(binding, boot, &m1n1, &add_on, &payload);
    Ok(Prepared { payload, evidence })
}

fn payload_evidence(
    binding: &RunBinding,
    boot: BootFiles,
    m1n1: &[u8],
    add_on: &install_env::P105ResizeAddOn,
    payload: &[u8],
) -> PayloadEvidence {
    let linux = &binding.routes.linux;
    PayloadEvidence {
        retained_boot_payload_sha256: linux.boot_payload_sha256.clone(),
        boot_payload_sha256: sha256(payload),
        boot_payload_bytes: payload.len() as u64,
        kernel: evidence(&boot.kernel),
        initrd: evidence(&boot.initrd),
        devicetree: evidence(&boot.tree),
        storage_fence: evidence(&add_on.storage_fence),
        authorized_keys: evidence(&add_on.authorized_keys),
        m1n1: evidence(m1n1),
        receipts: RetainedReceiptEvidence {
            orchard_repository: linux.orchard_repository.clone(),
            orchard_revision: linux.orchard_revision.clone(),
            index: linux.index.clone(),
            release: linux.release.clone(),
            platform_layer: linux.platform_layer.clone(),
            install_tools: linux.install_tools.clone(),
            m1n1: linux.m1n1.clone(),
            m1n1_revision: linux.m1n1_revision.clone(),
            m1n1_source_key: linux.m1n1_source_key.clone(),
            devicetree: linux.devicetree.clone(),
            storage_fence: linux.storage_fence.clone(),
            authorized_keys: linux.authorized_keys.clone(),
        },
    }
}

/// Sends the prepared retained payload through the unmarked ARM DFU route.
/// On P105 this identity is kDFU, where the running iBSS accepts patched
/// iBEC. A marked boot ROM belongs to another entry route.
pub fn enter_kdfu(
    executor: &Executor,
    session: &mut DeviceSession<Host>,
    binding: &RunBinding,
    prepared: &Prepared,
) -> Result<()> {
    let ecid = qualified_target(&binding.target)?;
    let device = session.check()?;
    if device.mode != Mode::Dfu || device.identity.pwned.is_some() {
        return Err(Error::new(
            Code::InvalidInput,
            "the P105 Linux route requires observed unmarked kDFU",
        ));
    }
    let observed_ecid = device
        .identity
        .ecid
        .as_deref()
        .and_then(parse_ecid)
        .ok_or_else(|| format_error("kDFU did not report the target ECID"))?;
    if observed_ecid != ecid {
        return Err(changed("kDFU belongs to another ECID"));
    }
    if prepared.evidence.retained_boot_payload_sha256 != binding.routes.linux.boot_payload_sha256
        || prepared.evidence.boot_payload_sha256 != sha256(&prepared.payload)
    {
        return Err(changed("the prepared P105 Linux payload changed"));
    }
    crate::ibss::start(executor, session, BOARD, None, |_| {
        Ok(prepared.payload.clone())
    })
}

/// Checks independent USB serial and receiver-protocol identity. The USB
/// network interface is accepted only after these checks succeed.
pub fn validate_receiver(
    binding: &RunBinding,
    observed: &ObservedReceiver,
    interface: &str,
) -> Result<ValidatedReceiver> {
    validate_receiver_for_target(&binding.target, observed, interface)
}

fn validate_receiver_for_target(
    target: &TargetBinding,
    observed: &ObservedReceiver,
    interface: &str,
) -> Result<ValidatedReceiver> {
    let target_ecid = qualified_target(target)?;
    let device = &observed.device;
    let info = &observed.info;
    if device.mode != Mode::Linux || device.system != Some(System::Install) {
        return Err(changed(
            "the observed Linux system is not the install receiver",
        ));
    }
    if info.protocol != orchard_usb::install::VERSION {
        return Err(format_error("the P105 install receiver protocol changed"));
    }
    if info.board != HARDWARE_MODEL || device.identity.board.as_deref() != Some(HARDWARE_MODEL) {
        return Err(changed("the P105 receiver board identity changed"));
    }
    let expected_ecid = format!("{target_ecid:x}");
    let receiver_ecid = info
        .ecid
        .as_deref()
        .filter(|value| *value == expected_ecid)
        .and_then(parse_ecid)
        .ok_or_else(|| format_error("the P105 receiver did not report its canonical bare ECID"))?;
    let serial_ecid = device
        .identity
        .ecid
        .as_deref()
        .and_then(parse_ecid)
        .ok_or_else(|| format_error("the P105 USB serial did not report an ECID"))?;
    if receiver_ecid != target_ecid || serial_ecid != target_ecid {
        return Err(changed("the P105 receiver belongs to another ECID"));
    }
    if !orchard_usb::canonical_boot_id(&info.boot_id) {
        return Err(format_error("the P105 receiver boot ID is not canonical"));
    }
    let serial_boot_id =
        device.identity.boot_id.as_deref().ok_or_else(|| {
            format_error("the P105 USB serial did not report a canonical boot ID")
        })?;
    if serial_boot_id != info.boot_id {
        return Err(changed(
            "the P105 USB serial and install receiver boot IDs differ",
        ));
    }
    if info.phase != Phase::Ready {
        return Err(changed(
            "the P105 install receiver is not in its initial ready phase",
        ));
    }
    if !orchard_usb::network_interface_name(interface) {
        return Err(format_error(
            "the P105 USB network interface name is invalid",
        ));
    }
    Ok(ValidatedReceiver {
        receiver_ecid: format!("{target_ecid:x}"),
        ecid_value: target_ecid,
        receiver_board: HARDWARE_MODEL.into(),
        boot_id: info.boot_id.clone(),
        protocol: info.protocol,
        phase: info.phase,
        plan_sha256: info.plan_sha256.clone(),
        usb_location: device.location.clone(),
        usb_interface: interface.into(),
    })
}

/// Runs the injected observation state machine. It pins the first valid boot
/// identity before waiting for USB networking and admits SSH once.
fn observe_and_admit_with(
    binding: &RunBinding,
    prepared: &Prepared,
    io: &mut impl RouteIo,
) -> Result<Ready> {
    if prepared.evidence.retained_boot_payload_sha256 != binding.routes.linux.boot_payload_sha256
        || prepared.evidence.boot_payload_sha256 != sha256(&prepared.payload)
    {
        return Err(changed("the prepared P105 Linux payload changed"));
    }
    observe_and_admit_target(
        &binding.target,
        &prepared.evidence,
        io,
        Instant::now() + OBSERVE_WAIT,
        OBSERVATIONS,
    )
}

fn observe_and_admit_target(
    target: &TargetBinding,
    payload: &PayloadEvidence,
    io: &mut impl RouteIo,
    deadline: Instant,
    observations: usize,
) -> Result<Ready> {
    let mut pinned: Option<(String, String, String, String)> = None;
    let mut admitted: Option<(ValidatedReceiver, SshAdmissionEvidence)> = None;
    for _ in 0..observations {
        let left = remaining(deadline)?;
        let Some(observed) = io.observe_receiver(left)? else {
            io.retry(remaining(deadline)?);
            continue;
        };
        let identity = validate_receiver_identity(target, &observed)?;
        let current = (
            identity.ecid.clone(),
            identity.board.clone(),
            identity.boot_id.clone(),
            identity.usb_location.clone(),
        );
        match &pinned {
            Some(first) if first != &current => {
                return Err(changed(
                    "the P105 receiver identity changed while USB networking appeared",
                ));
            }
            None => pinned = Some(current),
            _ => {}
        }
        remaining(deadline)?;
        let Some(interface) = io.resolve_interface(&observed.device)? else {
            io.retry(remaining(deadline)?);
            continue;
        };
        let receiver = validate_receiver_for_target(target, &observed, &interface)?;
        match &admitted {
            Some((first, evidence)) => {
                if first != &receiver {
                    return Err(changed(
                        "the P105 receiver identity changed during SSH admission",
                    ));
                }
                return Ok(Ready {
                    receiver_ecid: receiver.receiver_ecid,
                    receiver_board: receiver.receiver_board,
                    boot_id: receiver.boot_id,
                    protocol: receiver.protocol,
                    phase: receiver.phase,
                    plan_sha256: receiver.plan_sha256,
                    usb_location: receiver.usb_location,
                    usb_interface: receiver.usb_interface,
                    ssh_alias: evidence.alias.clone(),
                    host_key_blob_sha256: evidence.host_key_blob_sha256.clone(),
                    ssh_config_sha256: evidence.ssh_config_sha256.clone(),
                    known_hosts_sha256: evidence.known_hosts_sha256.clone(),
                    payload: payload.clone(),
                });
            }
            None => {
                remaining(deadline)?;
                let evidence = io.admit_ssh(&receiver)?;
                remaining(deadline)?;
                admitted = Some((receiver, evidence));
            }
        }
    }
    Err(Error::new(
        Code::Timeout,
        "the P105 install receiver did not expose its USB network interface in time",
    ))
}

fn remaining(deadline: Instant) -> Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Error::new(
            Code::Timeout,
            "the P105 install receiver observation deadline expired",
        ));
    }
    Ok(left)
}

/// Enters the retained image from kDFU, observes its install receiver and
/// admits Dropbear after identity. The returned evidence is ready for the
/// coordinator's canonical identity binding.
pub fn enter_and_admit(
    entry_store: &mut entry::Store,
    operation: Operation,
    executor: &Executor,
    mut session: DeviceSession<Host>,
    binding: &RunBinding,
    keys: &TransactionKeys,
    prepared: &Prepared,
    records: &Path,
    orchard_program: &Path,
) -> Result<AdmittedLinuxSession> {
    own_linux_recovery_start(entry_store, binding, operation, prepared, |dispatch| {
        if dispatch {
            enter_kdfu(executor, &mut session, binding, prepared)?;
        }
        session.wait_for(Mode::Linux, LINUX_WAIT)?;
        Ok(session.device().clone())
    })?;
    let admitted = admit_live_session(
        session,
        binding,
        keys,
        prepared,
        records,
        orchard_program,
        None,
    )?;
    let handle = entry_store.start(operation)?;
    entry_store.ready(handle, admitted.proof().clone())?;
    Ok(admitted)
}

/// Reopens one completed Linux recovery entry without resending iBSS or the
/// retained recovery payload. The live receiver, learned host key and SSH
/// records must reproduce the exact durable identity from the entry ledger.
pub fn reopen_ready(
    binding: &RunBinding,
    keys: &TransactionKeys,
    prepared: &Prepared,
    retained: &LinuxSessionEvidence,
    records: &Path,
    orchard_program: &Path,
) -> Result<AdmittedLinuxSession> {
    entry::linux_identity(binding, retained)?;
    let session = DeviceSession::start(Host, &linux_selector(&binding.target)?, None)?;
    reopen_ready_session(
        session,
        binding,
        keys,
        prepared,
        retained,
        records,
        orchard_program,
    )
}

fn reopen_ready_session(
    session: DeviceSession<Host>,
    binding: &RunBinding,
    keys: &TransactionKeys,
    prepared: &Prepared,
    retained: &LinuxSessionEvidence,
    records: &Path,
    orchard_program: &Path,
) -> Result<AdmittedLinuxSession> {
    admit_live_session(
        session,
        binding,
        keys,
        prepared,
        records,
        orchard_program,
        Some(retained),
    )
}

fn linux_selector(target: &TargetBinding) -> Result<Selector> {
    let ecid = qualified_target(target)?;
    Ok(Selector {
        ecid: Some(format!("{ecid:x}")),
        location: None,
        mode: Some(Mode::Linux),
    })
}

fn admit_live_session(
    mut session: DeviceSession<Host>,
    binding: &RunBinding,
    keys: &TransactionKeys,
    prepared: &Prepared,
    records: &Path,
    orchard_program: &Path,
    retained: Option<&LinuxSessionEvidence>,
) -> Result<AdmittedLinuxSession> {
    require_live_keys(binding, keys)?;
    let (ready, proof, transport) = {
        let mut io = LiveRouteIo {
            session: &mut session,
            records,
            orchard_program,
            identity: &keys.client_private,
            admitted: None,
        };
        if prepared.evidence.retained_boot_payload_sha256
            != binding.routes.linux.boot_payload_sha256
            || prepared.evidence.boot_payload_sha256 != sha256(&prepared.payload)
            || prepared.evidence.boot_payload_bytes != prepared.payload.len() as u64
        {
            return Err(changed("the prepared P105 Linux payload changed"));
        }
        let (ready, proof) = match retained {
            Some(retained) => reopen_ready_with(
                binding,
                &prepared.evidence,
                retained,
                &mut io,
                Instant::now() + OBSERVE_WAIT,
                OBSERVATIONS,
            )?,
            None => {
                let ready = observe_and_admit_with(binding, prepared, &mut io)?;
                let proof = entry::linux_identity(binding, &ready.identity_evidence())?;
                (ready, proof)
            }
        };
        let transport = io.take_admitted_transport().ok_or_else(|| {
            Error::new(
                Code::Refused,
                "the proved P105 Linux SSH transport was not retained",
            )
        })?;
        (ready, proof, transport)
    };
    Ok(AdmittedLinuxSession {
        transport,
        ready,
        proof,
        owner: SessionOwner { session },
    })
}

fn reopen_ready_with(
    binding: &RunBinding,
    payload: &PayloadEvidence,
    retained: &LinuxSessionEvidence,
    io: &mut impl RouteIo,
    deadline: Instant,
    observations: usize,
) -> Result<(Ready, ProvedIdentity)> {
    let retained_proof = entry::linux_identity(binding, retained)?;
    let ready = reobserve_retained(
        &binding.target,
        payload,
        retained,
        io,
        deadline,
        observations,
    )?;
    let current = ready.identity_evidence();
    let current_proof = entry::linux_identity(binding, &current)?;
    if current_proof.binding() != retained_proof.binding() {
        return Err(changed(
            "the current P105 Linux recovery proof differs from the entry ledger",
        ));
    }
    Ok((ready, current_proof))
}

fn reobserve_retained(
    target: &TargetBinding,
    payload: &PayloadEvidence,
    retained: &LinuxSessionEvidence,
    io: &mut impl RouteIo,
    deadline: Instant,
    observations: usize,
) -> Result<Ready> {
    let ready = observe_and_admit_target(target, payload, io, deadline, observations)?;
    require_retained_identity(retained, &ready.identity_evidence())?;
    Ok(ready)
}

fn own_linux_recovery_start(
    store: &mut entry::Store,
    binding: &RunBinding,
    operation: Operation,
    prepared: &Prepared,
    route: impl FnOnce(bool) -> Result<Device>,
) -> Result<String> {
    if !matches!(
        operation,
        Operation::LinuxPreflight | Operation::LinuxApply | Operation::OrchardInstall
    ) {
        return Err(Error::new(
            Code::Refused,
            "the operation does not use the P105 Linux recovery route",
        ));
    }
    let request_sha256 = linux_recovery_start_request(binding, operation, prepared)?;
    let handle = store.start(operation)?;
    let disposition = store.begin_call(handle, EntryAction::StartLinuxRecovery, &request_sha256)?;
    match &disposition {
        CallDisposition::Dispatch | CallDisposition::AlreadyObserved { .. } => {}
        CallDisposition::InspectionRequired => {
            return Err(Error::new(
                Code::Refused,
                "the P105 Linux recovery start requires inspection",
            ))
        }
    }
    let device = route(disposition == CallDisposition::Dispatch)?;
    let evidence_sha256 =
        linux_recovery_start_evidence(&binding.target, operation, &request_sha256, &device)?;
    match disposition {
        CallDisposition::Dispatch => {
            store.observe_call(handle, EntryAction::StartLinuxRecovery, &evidence_sha256)?;
        }
        CallDisposition::AlreadyObserved {
            evidence_sha256: retained,
        } if retained == evidence_sha256 => {}
        CallDisposition::AlreadyObserved { .. } => {
            return Err(changed(
                "the observed P105 Linux recovery start evidence changed",
            ))
        }
        CallDisposition::InspectionRequired => unreachable!("handled inspection disposition"),
    }
    Ok(evidence_sha256)
}

fn linux_recovery_start_request(
    binding: &RunBinding,
    operation: Operation,
    prepared: &Prepared,
) -> Result<String> {
    qualified_target(&binding.target)?;
    if prepared.evidence.retained_boot_payload_sha256 != binding.routes.linux.boot_payload_sha256
        || prepared.evidence.boot_payload_sha256 != sha256(&prepared.payload)
        || prepared.evidence.boot_payload_bytes != prepared.payload.len() as u64
    {
        return Err(changed("the prepared P105 Linux payload changed"));
    }
    entry::digest_value(&json!({
        "action": EntryAction::StartLinuxRecovery,
        "actual_boot_payload_sha256": prepared.evidence.boot_payload_sha256,
        "actual_boot_payload_bytes": prepared.evidence.boot_payload_bytes,
        "kind": "orchard.external-resize-linux-recovery-start.v1",
        "operation": operation,
        "retained_boot_payload_sha256": prepared.evidence.retained_boot_payload_sha256,
        "schema": 1,
        "target": binding.target,
    }))
}

fn linux_recovery_start_evidence(
    target: &TargetBinding,
    operation: Operation,
    request_sha256: &str,
    device: &Device,
) -> Result<String> {
    let target_ecid = qualified_target(target)?;
    let observed_ecid = device
        .identity
        .ecid
        .as_deref()
        .and_then(parse_ecid)
        .ok_or_else(|| format_error("the started P105 Linux USB identity has no ECID"))?;
    let boot_id = device
        .identity
        .boot_id
        .as_deref()
        .filter(|value| orchard_usb::canonical_boot_id(value))
        .ok_or_else(|| format_error("the started P105 Linux USB identity has no boot ID"))?;
    if device.mode != Mode::Linux
        || device.system != Some(System::Install)
        || device.identity.board.as_deref() != Some(HARDWARE_MODEL)
        || observed_ecid != target_ecid
        || device.location.is_empty()
        || device.location.len() > 128
        || !device
            .location
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(changed(
            "the started P105 Linux USB identity differs from the retained target",
        ));
    }
    entry::digest_value(&json!({
        "action": EntryAction::StartLinuxRecovery,
        "boot_id": boot_id,
        "ecid": format!("{target_ecid:x}"),
        "kind": "orchard.external-resize-linux-recovery-start-observation.v1",
        "location": device.location,
        "operation": operation,
        "request_sha256": request_sha256,
        "schema": 1,
        "target": target,
    }))
}

struct ReceiverIdentity {
    ecid: String,
    board: String,
    boot_id: String,
    usb_location: String,
}

fn validate_receiver_identity(
    target: &TargetBinding,
    observed: &ObservedReceiver,
) -> Result<ReceiverIdentity> {
    // A syntactically valid interface is supplied only to reuse the complete
    // identity validator. Network resolution itself still follows identity.
    let receiver = validate_receiver_for_target(target, observed, "en0")?;
    Ok(ReceiverIdentity {
        ecid: receiver.receiver_ecid,
        board: receiver.receiver_board,
        boot_id: receiver.boot_id,
        usb_location: receiver.usb_location,
    })
}

struct LiveRouteIo<'a> {
    session: &'a mut DeviceSession<Host>,
    records: &'a Path,
    orchard_program: &'a Path,
    identity: &'a Path,
    admitted: Option<SshTransport>,
}

impl RouteIo for LiveRouteIo<'_> {
    fn observe_receiver(&mut self, remaining: Duration) -> Result<Option<ObservedReceiver>> {
        let deadline = Instant::now() + remaining;
        let device = match self.session.check() {
            Ok(device) => device.clone(),
            Err(error) if matches!(error.code, Code::NoDevice | Code::Usb | Code::Timeout) => {
                return Ok(None)
            }
            Err(error) => return Err(error),
        };
        let mut receiver = match orchard_usb::install::Session::open_with_timeout(
            &device,
            deadline.saturating_duration_since(Instant::now()),
        ) {
            Ok(receiver) => receiver,
            Err(orchard_usb::install::Failure::Usb(_)) => return Ok(None),
            Err(error) => {
                return Err(Error::new(
                    Code::Usb,
                    format!("opening the P105 install receiver: {error}"),
                ))
            }
        };
        let info =
            match receiver.info_with_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(info) => info,
                Err(orchard_usb::install::Failure::Usb(_)) => return Ok(None),
                Err(error) => {
                    return Err(Error::new(
                        Code::Usb,
                        format!("reading the P105 install receiver identity: {error}"),
                    ))
                }
            };
        Ok(Some(ObservedReceiver { device, info }))
    }

    fn resolve_interface(&mut self, device: &Device) -> Result<Option<String>> {
        let mut found = orchard_usb::network_interfaces(std::slice::from_ref(device));
        Ok(found.pop().flatten())
    }

    fn admit_ssh(&mut self, receiver: &ValidatedReceiver) -> Result<SshAdmissionEvidence> {
        if self.admitted.is_some() {
            return Err(Error::new(
                Code::Refused,
                "the P105 Linux SSH transport was already admitted",
            ));
        }
        let transport = SshTransport::linux_recovery_after_identity(
            self.records,
            receiver.ecid_value,
            &receiver.boot_id,
            &receiver.usb_interface,
            self.orchard_program,
            self.identity,
        )?;
        transport.admit()?;
        let evidence = transport.evidence()?;
        let admitted = admission_evidence(&evidence)?;
        self.admitted = Some(transport);
        Ok(admitted)
    }

    fn take_admitted_transport(&mut self) -> Option<SshTransport> {
        self.admitted.take()
    }

    fn retry(&mut self, remaining: Duration) {
        std::thread::sleep(remaining.min(Duration::from_millis(200)));
    }
}

fn require_live_keys(binding: &RunBinding, keys: &TransactionKeys) -> Result<()> {
    require_live_key_receipts(
        &binding.run_id,
        &binding.routes.linux.authorized_key_blob_sha256,
        &binding.routes.linux.authorized_keys.sha256,
        keys,
    )
}

fn require_live_key_receipts(
    run_id: &str,
    authorized_key_blob_sha256: &str,
    authorized_keys_sha256: &str,
    keys: &TransactionKeys,
) -> Result<()> {
    if keys.run_id != run_id
        || keys.client_public.blob_sha256 != authorized_key_blob_sha256
        || keys.linux_authorized_sha256 != authorized_keys_sha256
    {
        return Err(changed(
            "the live P105 Linux recovery key differs from the retained route",
        ));
    }
    Ok(())
}

fn require_retained_identity(
    retained: &LinuxSessionEvidence,
    current: &LinuxSessionEvidence,
) -> Result<()> {
    if retained != current {
        return Err(changed(
            "the current P105 Linux recovery differs from its retained identity",
        ));
    }
    Ok(())
}

fn admission_evidence(evidence: &TransportEvidence) -> Result<SshAdmissionEvidence> {
    if !valid_sha(&evidence.host_key_blob_sha256)
        || !valid_sha(&evidence.config_sha256)
        || !valid_sha(&evidence.known_hosts_sha256)
    {
        return Err(format_error(
            "the admitted P105 Linux SSH evidence is invalid",
        ));
    }
    Ok(SshAdmissionEvidence {
        alias: evidence.alias.clone(),
        host_key_blob_sha256: evidence.host_key_blob_sha256.clone(),
        ssh_config_sha256: evidence.config_sha256.clone(),
        known_hosts_sha256: evidence.known_hosts_sha256.clone(),
    })
}

fn read_receipt(executor: &Executor, retained: &ContentReceipt, name: &str) -> Result<Vec<u8>> {
    require_content(retained, name)?;
    let receipt = Receipt {
        url: retained.url.clone(),
        bytes: retained.bytes,
        sha256: retained.sha256.clone(),
        expanded_bytes: None,
    };
    let path = executor.download(&receipt)?;
    let bytes = fs::read(&path).context(path.display())?;
    if bytes.len() as u64 != retained.bytes || sha256(&bytes) != retained.sha256 {
        return Err(changed(format!(
            "the retained {name} changed while it was read"
        )));
    }
    Ok(bytes)
}

fn content_binding(receipt: &Receipt, name: &str) -> Result<ContentReceipt> {
    let binding = ContentReceipt {
        url: receipt.url.clone(),
        bytes: receipt.bytes,
        sha256: receipt.sha256.clone(),
    };
    require_content(&binding, name)?;
    Ok(binding)
}

fn member_binding(path: &str, mode: u32, bytes: &[u8]) -> MemberReceipt {
    MemberReceipt {
        path: path.into(),
        bytes: bytes.len() as u64,
        mode,
        sha256: sha256(bytes),
    }
}

fn text<'a>(bytes: &'a [u8], name: &str) -> Result<&'a str> {
    std::str::from_utf8(bytes)
        .map_err(|_| format_error(format!("the retained {name} is not UTF-8")))
}

fn require_receipt(actual: &Receipt, retained: &ContentReceipt, name: &str) -> Result<()> {
    require_content(retained, name)?;
    if actual.url != retained.url
        || actual.bytes != retained.bytes
        || actual.sha256 != retained.sha256
    {
        return Err(changed(format!(
            "the {name} differs from its retained receipt"
        )));
    }
    Ok(())
}

fn require_content(receipt: &ContentReceipt, name: &str) -> Result<()> {
    if receipt.url.is_empty() || receipt.bytes == 0 || !valid_sha(&receipt.sha256) {
        return Err(format_error(format!(
            "the retained {name} receipt is invalid"
        )));
    }
    Ok(())
}

fn require_member(receipt: &MemberReceipt, path: &str, mode: u32, name: &str) -> Result<()> {
    if receipt.path != path
        || receipt.mode != mode
        || receipt.bytes == 0
        || !valid_sha(&receipt.sha256)
    {
        return Err(format_error(format!(
            "the retained {name} receipt is invalid"
        )));
    }
    Ok(())
}

fn require_member_bytes(receipt: &MemberReceipt, bytes: &[u8], name: &str) -> Result<()> {
    if receipt.bytes != bytes.len() as u64 || receipt.sha256 != sha256(bytes) {
        return Err(changed(format!(
            "the {name} bytes differ from their retained receipt"
        )));
    }
    Ok(())
}

fn qualified_target(target: &TargetBinding) -> Result<u64> {
    let ecid = target.ecid.strip_prefix("0x").and_then(|hex| {
        let value = u64::from_str_radix(hex, 16).ok()?;
        (value != 0 && format!("0x{value:x}") == target.ecid).then_some(value)
    });
    if target.board != BOARD
        || target.hardware_model != HARDWARE_MODEL
        || target.product != PRODUCT
        || target.ios_build != IOS_BUILD
        || target.capacity_bytes != CAPACITY_BYTES
        || ecid.is_none()
    {
        return Err(format_error(
            "the Linux recovery target is not the qualified P105 configuration",
        ));
    }
    Ok(ecid.expect("checked above"))
}

fn parse_ecid(value: &str) -> Option<u64> {
    let hex = value.strip_prefix("0x").unwrap_or(value);
    let parsed = u64::from_str_radix(hex, 16).ok()?;
    (parsed != 0).then_some(parsed)
}

#[cfg(test)]
fn read_small(path: &Path, maximum: u64, name: &str) -> Result<Vec<u8>> {
    read_small_with(path, maximum, name, || {})
}

#[cfg(test)]
fn read_small_with(
    path: &Path,
    maximum: u64,
    name: &str,
    after_open: impl FnOnce(),
) -> Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let opened = file.metadata().context(path.display())?;
    let named = fs::symlink_metadata(path).context(path.display())?;
    if !safe_private_file(&opened, maximum) || !same_file(&opened, &named) {
        return Err(changed(format!("the {name} file has unsafe metadata")));
    }
    after_open();
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    (&mut file)
        .take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .context(path.display())?;
    let opened_after = file.metadata().context(path.display())?;
    let named_after = fs::symlink_metadata(path).context(path.display())?;
    if bytes.len() as u64 != opened.len()
        || !same_metadata(&opened, &opened_after)
        || !same_file(&opened_after, &named_after)
        || !safe_private_file(&named_after, maximum)
    {
        return Err(changed(format!("the {name} changed while it was read")));
    }
    Ok(bytes)
}

#[cfg(test)]
fn safe_private_file(metadata: &fs::Metadata, maximum: u64) -> bool {
    metadata.file_type().is_file()
        && metadata.uid() == effective_uid()
        && metadata.nlink() == 1
        && metadata.mode() & 0o7777 == 0o600
        && metadata.len() > 0
        && metadata.len() <= maximum
}

#[cfg(test)]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(test)]
fn same_metadata(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    same_file(left, right)
        && left.uid() == right.uid()
        && left.nlink() == right.nlink()
        && left.mode() == right.mode()
        && left.len() == right.len()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
}

#[cfg(test)]
fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
fn learned_host_key_blob_sha256(known_hosts: &[u8]) -> Result<String> {
    let line = std::str::from_utf8(known_hosts)
        .map_err(|_| format_error("the learned P105 host key is not UTF-8"))?
        .strip_suffix('\n')
        .ok_or_else(|| format_error("the learned P105 host key has no final newline"))?;
    let mut fields = line.split(' ');
    let alias = fields.next().unwrap_or_default();
    let algorithm = fields.next();
    let encoded = fields.next().unwrap_or_default();
    if alias.is_empty()
        || algorithm != Some("ssh-ed25519")
        || encoded.is_empty()
        || fields.next().is_some()
    {
        return Err(format_error(
            "the learned P105 host key is not one Ed25519 known-hosts entry",
        ));
    }
    ed25519_blob_sha256(encoded, "the learned P105 host key")
}

fn transaction_key_blob_sha256(line: &str) -> Result<String> {
    let line = line
        .strip_suffix('\n')
        .ok_or_else(|| format_error("the Linux recovery public key has no final newline"))?;
    let mut fields = line.split(' ');
    if fields.next() != Some("ssh-ed25519") {
        return Err(format_error("the Linux recovery public key is not Ed25519"));
    }
    let encoded = fields.next().unwrap_or_default();
    if encoded.is_empty() || fields.next().is_some() {
        return Err(format_error(
            "the Linux recovery public key is not one canonical key",
        ));
    }
    ed25519_blob_sha256(encoded, "the Linux recovery public key")
}

fn ed25519_blob_sha256(encoded: &str, name: &str) -> Result<String> {
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| format_error(format!("{name} blob is not base64")))?;
    if blob.len() != 51
        || blob.get(0..4) != Some(11u32.to_be_bytes().as_slice())
        || blob.get(4..15) != Some(b"ssh-ed25519")
        || blob.get(15..19) != Some(32u32.to_be_bytes().as_slice())
        || base64::engine::general_purpose::STANDARD.encode(&blob) != encoded
    {
        return Err(format_error(format!(
            "{name} blob is not canonical Ed25519"
        )));
    }
    Ok(sha256(&blob))
}

fn evidence(bytes: &[u8]) -> ByteEvidence {
    ByteEvidence {
        bytes: bytes.len() as u64,
        sha256: sha256(bytes),
    }
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_revision(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message.into())
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::journal::{
        NativeInputsBinding, NativeMaterializationBinding, NativePublicKeyBinding,
        NativeRouteBinding, ProviderBinding, RouteBinding,
    };
    use crate::external_resize::transaction_keys::PublicKey;
    use std::collections::VecDeque;
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;

    const ECID: u64 = 0x1f5e41c7da8;
    const BOOT_A: &str = "11111111-1111-4111-8111-111111111111";
    const BOOT_B: &str = "22222222-2222-4222-8222-222222222222";
    const H: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[derive(Clone)]
    struct TestDiscovery(Vec<Device>);

    impl orchard_usb::Discovery for TestDiscovery {
        fn list(&mut self) -> std::result::Result<Vec<Device>, orchard_usb::Error> {
            Ok(self.0.clone())
        }
    }

    fn target() -> TargetBinding {
        TargetBinding {
            board: BOARD.into(),
            hardware_model: HARDWARE_MODEL.into(),
            product: PRODUCT.into(),
            ios_build: IOS_BUILD.into(),
            ecid: format!("0x{ECID:x}"),
            capacity_bytes: CAPACITY_BYTES,
        }
    }

    fn observed(boot_id: &str) -> ObservedReceiver {
        ObservedReceiver {
            device: Device {
                mode: Mode::Linux,
                system: Some(System::Install),
                location: "0x2110000".into(),
                product: Some("Orchard Install".into()),
                identity: orchard_usb::Identity {
                    ecid: Some(format!("{ECID:x}")),
                    board: Some(HARDWARE_MODEL.into()),
                    boot_id: Some(boot_id.into()),
                    ..Default::default()
                },
            },
            info: Info {
                protocol: orchard_usb::install::VERSION,
                ecid: Some(format!("{ECID:x}")),
                board: HARDWARE_MODEL.into(),
                boot_id: boot_id.into(),
                phase: Phase::Ready,
                plan_sha256: None,
                staged: Vec::new(),
                stream: None,
                record: None,
                error: None,
            },
        }
    }

    fn content(name: &str, digest: &str) -> ContentReceipt {
        ContentReceipt {
            url: format!("https://example.invalid/{name}"),
            bytes: 10,
            sha256: digest.into(),
        }
    }

    fn member(path: &str, mode: u32) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1,
            mode,
            sha256: H.into(),
        }
    }

    fn payload() -> PayloadEvidence {
        let byte = ByteEvidence {
            bytes: 1,
            sha256: H.into(),
        };
        PayloadEvidence {
            retained_boot_payload_sha256: H.into(),
            boot_payload_sha256: H.into(),
            boot_payload_bytes: 1,
            kernel: byte.clone(),
            initrd: byte.clone(),
            devicetree: byte.clone(),
            storage_fence: byte.clone(),
            authorized_keys: byte.clone(),
            m1n1: byte,
            receipts: RetainedReceiptEvidence {
                orchard_repository: "OrchardLinux/orchard".into(),
                orchard_revision: "d".repeat(40),
                index: content("index.toml", H),
                release: content("release.toml", H),
                platform_layer: content("layer.tar.gz", H),
                install_tools: content("tools.tar.gz", H),
                m1n1: content("m1n1.macho", H),
                m1n1_revision: "e".repeat(40),
                m1n1_source_key: H.into(),
                devicetree: member("boot/p105.dtb", 0o644),
                storage_fence: member("install/storage-fence", 0o755),
                authorized_keys: member("install/authorized_keys", 0o600),
            },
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

    fn run_binding() -> RunBinding {
        RunBinding {
            board_data: super::super::journal::test_board_data_binding(),
            run_id: "12345678-1234-4234-8234-123456789abc".into(),
            target: target(),
            release: ReleaseBinding {
                index_sha256: H.into(),
                archive_sha256: "b".repeat(64),
                manifest_sha256: "c".repeat(64),
                source_revision: "1".repeat(40),
                driver_revision: "2".repeat(40),
                orchard_recovery_revision: "3".repeat(40),
                storage_fence_sha256: "d".repeat(64),
            },
            routes: RouteBinding {
                native: NativeRouteBinding {
                    name: "p105-resize-native".into(),
                    provider: ProviderBinding {
                        repository: "example/native-provider".into(),
                        revision: "4".repeat(40),
                        index: content("native-index.json", H),
                        archive: content("native.tar.gz", &"b".repeat(64)),
                        manifest_sha256: "c".repeat(64),
                        materializer: member("bin/materialize-native", 0o755),
                        recipe: member("recipe/p105-13G36.json", 0o644),
                    },
                    launch_contract_sha256: "d".repeat(64),
                    materialization: NativeMaterializationBinding {
                        request: member("materialize-request.json", 0o600),
                        manifest: member("MANIFEST.json", 0o600),
                        client_public: public_key("orchard-p105-client-123456", H),
                        host_public: public_key("orchard-p105-host-123456", &"b".repeat(64)),
                    },
                    launcher: member("bin/launch-native", 0o755),
                    host_key: member("etc/ssh/ssh_host_ed25519_key.pub", 0o644),
                    inputs: NativeInputsBinding {
                        ios_kloader: member("inputs/kloader", 0o755),
                        ibss_raw: member("inputs/iBSS.raw", 0o644),
                        ibec_raw: member("inputs/iBEC.raw", 0o644),
                        ramdisk: member("inputs/ramdisk.dmg", 0o600),
                        devicetree_img3: member("inputs/devicetree.img3", 0o644),
                        kernelcache_img3: member("inputs/kernelcache.img3", 0o644),
                        recovery_marker: member("inputs/recovery-marker", 0o644),
                    },
                    boot_payload_sha256: H.into(),
                },
                linux: LinuxRouteBinding {
                    name: "p105-resize-linux".into(),
                    orchard_repository: "OrchardLinux/orchard".into(),
                    orchard_revision: "5".repeat(40),
                    index: content("index.toml", H),
                    release: content("release.toml", &"b".repeat(64)),
                    platform_layer: content("platform.tar.gz", &"c".repeat(64)),
                    install_tools: content("install-tools.tar.gz", &"d".repeat(64)),
                    m1n1: content("m1n1-armv7.macho", H),
                    m1n1_revision: "6".repeat(40),
                    m1n1_source_key: "b".repeat(64),
                    devicetree: member("boot/p105.dtb", 0o644),
                    storage_fence: member("install/storage-fence", 0o755),
                    authorized_keys: member("install/authorized_keys", 0o600),
                    authorized_key_blob_sha256: "b".repeat(64),
                    boot_payload_sha256: H.into(),
                },
            },
        }
    }

    fn prepared() -> Prepared {
        let bytes = vec![7];
        let mut payload = payload();
        payload.boot_payload_sha256 = sha256(&bytes);
        payload.boot_payload_bytes = bytes.len() as u64;
        Prepared {
            payload: bytes,
            evidence: payload,
        }
    }

    fn private_entry_store(binding: &RunBinding) -> (tempfile::TempDir, PathBuf, entry::Store) {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("entry");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let store = entry::Store::open_or_create(&directory, binding).unwrap();
        (temporary, directory, store)
    }

    struct ReleaseFixture {
        _temporary: tempfile::TempDir,
        executor: Executor,
        target: TargetBinding,
        release: ReleaseBinding,
        index: Receipt,
        keys: TransactionKeys,
        release_path: PathBuf,
    }

    fn release_fixture(swapped_roles: bool, storage_fence: bool) -> ReleaseFixture {
        release_fixture_with(swapped_roles, storage_fence, |_| {})
    }

    fn release_fixture_with(swapped_roles: bool, storage_fence: bool, edit_source: impl FnOnce(&mut serde_json::Value)) -> ReleaseFixture {
        let temporary = tempfile::tempdir().unwrap();
        let release_path = temporary.path().join("release-armv7.toml");
        let cache = temporary.path().join("cache");
        let (events, _) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &cache, events);

        let mut tree = vec![0u8; 40];
        tree[..4].copy_from_slice(&[0xd0, 0x0d, 0xfe, 0xed]);
        tree[4..8].copy_from_slice(&40u32.to_be_bytes());
        let layer = targz(&[
            ("usr/lib/modules/6.1/vmlinuz", b"KERNEL"),
            ("usr/lib/modules/6.1/initrd", b"INITRD"),
            ("usr/lib/modules/6.1/dtb/s5l8942x-p105.dtb", tree.as_slice()),
        ]);
        let mut tool_names = vec![
            "run",
            "udhcpd.conf",
            "orchard-write",
            "dropbear",
            "resize2fs",
            "tune2fs",
            "orchard-install-usb",
            "install_device.py",
            "boot-entries",
        ];
        if storage_fence {
            tool_names.push("storage-fence");
        }
        let m1n1 = macho_arm();
        let mut source = serde_json::json!({
            "schema": 1, "orchard_revision": "6".repeat(40),
            "m1n1": {"revision": "c".repeat(40), "key": "b".repeat(64), "sha256": sha256(&m1n1)},
            "layers": {"armv7": sha256(&layer)},
        });
        edit_source(&mut source);
        let source_bytes = serde_json::to_vec(&source).unwrap();
        let mut tools_files: Vec<(&str, &[u8])> = tool_names
            .iter()
            .map(|name| (*name, &b"tool bytes\n"[..]))
            .collect();
        if !source.is_null() {
            tools_files.push(("armv7-platform-source.json", &source_bytes));
        }
        let tools = targz(&tools_files);
        let layer_receipt = write_receipt(temporary.path(), "layer.tar.gz", &layer);
        let tools_receipt = write_receipt(temporary.path(), "install-tools.tar.gz", &tools);
        let m1n1_receipt = write_receipt(temporary.path(), "m1n1-armv7.macho", &m1n1);
        let (platform_receipt, install_receipt) = match swapped_roles {
            true => (&tools_receipt, &layer_receipt),
            false => (&layer_receipt, &tools_receipt),
        };
        let release_text = format!(
            "schema = 2\nkind = \"orchard.install\"\nname = \"Omarchy A\"\nversion = \"test\"\n\
             [root]\n{}[root.map]\n{}[m1n1]\n{}[install_tools]\n{}\
             [platforms.armv7]\nboards = [\"p105\"]\n[platforms.armv7.layer]\n{}",
            receipt_toml(&layer_receipt),
            receipt_toml(&layer_receipt),
            receipt_toml(&m1n1_receipt),
            receipt_toml(install_receipt),
            receipt_toml(platform_receipt),
        );
        fs::write(&release_path, release_text.as_bytes()).unwrap();
        let release_receipt = receipt_for_path(&release_path, release_text.as_bytes());
        let index_path = temporary.path().join("index.toml");
        let index_text = format!(
            "schema = 2\nkind = \"orchard.index\"\n[releases.armv7]\n{}",
            receipt_toml(&release_receipt),
        );
        fs::write(&index_path, index_text.as_bytes()).unwrap();
        let index = receipt_for_path(&index_path, index_text.as_bytes());

        let mut blob = Vec::new();
        blob.extend_from_slice(&11u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&32u32.to_be_bytes());
        blob.extend_from_slice(&[7u8; 32]);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
        let linux_authorized_line = format!("ssh-ed25519 {encoded}\n");
        let public = PublicKey {
            path: temporary.path().join("client.pub"),
            line: format!("ssh-ed25519 {encoded} orchard-test\n"),
            comment: "orchard-test".into(),
            line_sha256: H.into(),
            blob_sha256: sha256(&blob),
        };
        let keys = TransactionKeys {
            run_id: "12345678-1234-4123-8123-123456789abc".into(),
            directory: temporary.path().join("keys"),
            client_private: temporary.path().join("client"),
            client_public: public.clone(),
            native_host_private: temporary.path().join("host"),
            native_host_public: public,
            native_host_ssh_key: format!("ssh-ed25519 {encoded}"),
            linux_authorized_sha256: sha256(linux_authorized_line.as_bytes()),
            linux_authorized_line,
        };
        let release = ReleaseBinding {
            index_sha256: "1".repeat(64),
            archive_sha256: "2".repeat(64),
            manifest_sha256: "3".repeat(64),
            source_revision: "4".repeat(40),
            driver_revision: "5".repeat(40),
            orchard_recovery_revision: "6".repeat(40),
            storage_fence_sha256: sha256(b"tool bytes\n"),
        };
        ReleaseFixture {
            _temporary: temporary,
            executor,
            target: target(),
            release,
            index,
            keys,
            release_path,
        }
    }

    fn write_receipt(directory: &Path, name: &str, bytes: &[u8]) -> Receipt {
        let path = directory.join(name);
        fs::write(&path, bytes).unwrap();
        receipt_for_path(&path, bytes)
    }

    fn receipt_for_path(path: &Path, bytes: &[u8]) -> Receipt {
        Receipt {
            url: format!("file://{}", path.display()),
            bytes: bytes.len() as u64,
            sha256: sha256(bytes),
            expanded_bytes: None,
        }
    }

    fn receipt_toml(receipt: &Receipt) -> String {
        format!(
            "url = {:?}\nbytes = {}\nsha256 = {:?}\n",
            receipt.url, receipt.bytes, receipt.sha256
        )
    }

    fn macho_arm() -> Vec<u8> {
        let mut macho = vec![0xce, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 0];
        macho.extend([0u8; 8]);
        macho.extend(1u32.to_le_bytes());
        macho.extend(56u32.to_le_bytes());
        macho.extend(0u32.to_le_bytes());
        macho.extend(1u32.to_le_bytes());
        macho.extend(56u32.to_le_bytes());
        macho.extend(b"__LAST\0\0\0\0\0\0\0\0\0\0");
        macho.extend(0x8000u32.to_le_bytes());
        macho.extend(0u32.to_le_bytes());
        macho.extend(84u32.to_le_bytes());
        macho.extend([0u8; 20]);
        assert_eq!(macho.len(), 84);
        macho
    }

    struct TestIo {
        observations: VecDeque<Option<ObservedReceiver>>,
        interfaces: VecDeque<Option<String>>,
        admission: SshAdmissionEvidence,
        calls: Vec<&'static str>,
    }

    impl RouteIo for TestIo {
        fn observe_receiver(&mut self, _remaining: Duration) -> Result<Option<ObservedReceiver>> {
            self.calls.push("observe");
            Ok(self.observations.pop_front().unwrap_or(None))
        }

        fn resolve_interface(&mut self, _device: &Device) -> Result<Option<String>> {
            self.calls.push("interface");
            Ok(self.interfaces.pop_front().unwrap_or(None))
        }

        fn admit_ssh(&mut self, _receiver: &ValidatedReceiver) -> Result<SshAdmissionEvidence> {
            self.calls.push("admit");
            Ok(self.admission.clone())
        }

        fn retry(&mut self, _remaining: Duration) {
            self.calls.push("retry");
        }
    }

    fn io(
        observations: impl IntoIterator<Item = Option<ObservedReceiver>>,
        interfaces: impl IntoIterator<Item = Option<&'static str>>,
    ) -> TestIo {
        TestIo {
            observations: observations.into_iter().collect(),
            interfaces: interfaces
                .into_iter()
                .map(|name| name.map(str::to_owned))
                .collect(),
            admission: SshAdmissionEvidence {
                alias: "orchard-resize-linux-1f5e41c7da8-11111111111141118111111111111111".into(),
                host_key_blob_sha256: "b".repeat(64),
                ssh_config_sha256: "c".repeat(64),
                known_hosts_sha256: "d".repeat(64),
            },
            calls: Vec::new(),
        }
    }

    #[test]
    fn stale_index_release_is_rejected() {
        let fixture = release_fixture(false, true);
        fs::write(&fixture.release_path, b"stale release bytes").unwrap();
        let error = bind(
            &fixture.executor,
            &fixture.target,
            &fixture.release,
            &fixture.index,
            &fixture.keys,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("differs from the release"),
            "{error}"
        );
    }

    #[test]
    fn swapped_release_roles_are_rejected() {
        let fixture = release_fixture(true, true);
        let error = bind(
            &fixture.executor,
            &fixture.target,
            &fixture.release,
            &fixture.index,
            &fixture.keys,
        )
        .unwrap_err();
        assert!(error.to_string().contains("platform layer"), "{error}");
    }

    #[test]
    fn missing_fence_and_key_are_rejected() {
        let without_fence = release_fixture(false, false);
        let error = resolve_public(
            &without_fence.executor,
            &without_fence.target,
            &without_fence.release,
            &without_fence.index,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("storage-fence"), "{error}");

        let mut without_key = release_fixture(false, true);
        without_key.keys.linux_authorized_line.clear();
        without_key.keys.linux_authorized_sha256 = sha256(b"");
        let error = bind(
            &without_key.executor,
            &without_key.target,
            &without_key.release,
            &without_key.index,
            &without_key.keys,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("public key"), "{error}");
    }

    #[test]
    fn public_release_gate_finishes_before_transaction_binding() {
        let fixture = release_fixture(false, true);
        let public = resolve_public(
            &fixture.executor,
            &fixture.target,
            &fixture.release,
            &fixture.index,
        )
        .unwrap();

        fs::write(&fixture.release_path, b"changed after public verification").unwrap();
        let binding = bind_transaction(&public, &fixture.target, &fixture.keys).unwrap();
        assert_eq!(binding.release, public.release);
        assert_eq!(binding.platform_layer, public.platform_layer);
        assert_eq!(binding.install_tools, public.install_tools);
        assert_eq!(binding.m1n1, public.m1n1);
    }

    #[test]
    fn public_route_must_match_the_shared_release_snapshot() {
        let fixture = release_fixture(false, true);
        let public = resolve_public(
            &fixture.executor,
            &fixture.target,
            &fixture.release,
            &fixture.index,
        )
        .unwrap();
        let release_text = fs::read_to_string(&fixture.release_path).unwrap();
        let snapshot = ReleaseSnapshot {
            index: fixture.index.clone(),
            selected: Receipt {
                url: public.release.url.clone(),
                bytes: public.release.bytes,
                sha256: public.release.sha256.clone(),
                expanded_bytes: None,
            },
            release: release::parse_release(&release_text, "file:///").unwrap(),
        };
        require_snapshot(&public, &snapshot).unwrap();

        let mut changed = snapshot;
        changed.selected.sha256 = "f".repeat(64);
        assert_eq!(
            require_snapshot(&public, &changed).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn transaction_binding_rejects_a_target_swap() {
        let fixture = release_fixture(false, true);
        let public = resolve_public(
            &fixture.executor,
            &fixture.target,
            &fixture.release,
            &fixture.index,
        )
        .unwrap();
        let mut changed_target = fixture.target.clone();
        changed_target.ecid = "0x1".into();
        let error = bind_transaction(&public, &changed_target, &fixture.keys)
            .unwrap_err()
            .to_string();
        assert!(error.contains("different target"), "{error}");
    }

    #[test]
    fn production_builder_returns_a_complete_receipt_bound_route() {
        let fixture = release_fixture(false, true);
        let binding = bind(
            &fixture.executor,
            &fixture.target,
            &fixture.release,
            &fixture.index,
            &fixture.keys,
        )
        .unwrap();
        assert_eq!(
            binding.orchard_revision,
            fixture.release.orchard_recovery_revision
        );
        assert_eq!(
            binding.storage_fence.sha256,
            fixture.release.storage_fence_sha256
        );
        assert_eq!(binding.devicetree.path, "boot/p105.dtb");
        assert_eq!(binding.storage_fence.mode, 0o755);
        assert_eq!(binding.authorized_keys.mode, 0o600);
        assert_eq!(binding.m1n1_revision, "c".repeat(40));
        assert_eq!(binding.m1n1_source_key, "b".repeat(64));
        assert_eq!(
            binding.boot_payload_sha256,
            journal::linux_route_boot_payload_sha256(&fixture.target, &binding).unwrap()
        );
    }

    #[test]
    fn preflight_rejects_missing_or_swapped_platform_source() {
        use serde_json::{Value, json};
        for edit in [
            (|s: &mut Value| *s = Value::Null) as fn(&mut Value),
            |s| s["orchard_revision"] = json!("7".repeat(40)),
            |s| s["m1n1"]["sha256"] = json!("a".repeat(64)),
            |s| s["layers"]["armv7"] = json!("a".repeat(64)),
            |s| s["m1n1"]["revision"] = json!("main"),
        ] {
            let f = release_fixture_with(false, true, edit);
            assert!(resolve_public(&f.executor, &f.target, &f.release, &f.index).is_err());
        }
    }

    #[test]
    fn linux_recovery_start_is_owned_once_and_reopens_as_observed() {
        let binding = run_binding();
        let prepared = prepared();
        let (_temporary, directory, mut store) = private_entry_store(&binding);
        let handle = store.start(Operation::LinuxPreflight).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::KloaderIbss, H)
                .unwrap(),
            CallDisposition::Dispatch
        );
        store
            .observe_call(handle, EntryAction::KloaderIbss, &"b".repeat(64))
            .unwrap();

        let mut starts = 0;
        let evidence = own_linux_recovery_start(
            &mut store,
            &binding,
            Operation::LinuxPreflight,
            &prepared,
            |dispatch| {
                assert!(dispatch);
                starts += 1;
                Ok(observed(BOOT_A).device)
            },
        )
        .unwrap();
        assert_eq!(starts, 1);
        assert!(valid_sha(&evidence));
        drop(store);

        let mut reopened = entry::Store::open_or_create(&directory, &binding).unwrap();
        let reopened_evidence = own_linux_recovery_start(
            &mut reopened,
            &binding,
            Operation::LinuxPreflight,
            &prepared,
            |dispatch| {
                assert!(!dispatch);
                Ok(observed(BOOT_A).device)
            },
        )
        .unwrap();
        assert_eq!(reopened_evidence, evidence);
        assert_eq!(starts, 1);

        let changed = own_linux_recovery_start(
            &mut reopened,
            &binding,
            Operation::LinuxPreflight,
            &prepared,
            |dispatch| {
                assert!(!dispatch);
                Ok(observed(BOOT_B).device)
            },
        )
        .unwrap_err();
        assert_eq!(changed.code, Code::DeviceChanged);
    }

    #[test]
    fn interrupted_linux_recovery_start_refuses_replay() {
        let binding = run_binding();
        let prepared = prepared();
        let (_temporary, directory, mut store) = private_entry_store(&binding);
        let handle = store.start(Operation::LinuxApply).unwrap();
        store
            .begin_call(handle, EntryAction::KloaderIbss, H)
            .unwrap();
        store
            .observe_call(handle, EntryAction::KloaderIbss, &"b".repeat(64))
            .unwrap();
        let request =
            linux_recovery_start_request(&binding, Operation::LinuxApply, &prepared).unwrap();
        assert_eq!(
            store
                .begin_call(handle, EntryAction::StartLinuxRecovery, &request)
                .unwrap(),
            CallDisposition::Dispatch
        );
        drop(store);

        let mut reopened = entry::Store::open_or_create(&directory, &binding).unwrap();
        let error = own_linux_recovery_start(
            &mut reopened,
            &binding,
            Operation::LinuxApply,
            &prepared,
            |_| panic!("an interrupted Linux recovery start must not replay"),
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Refused);
        assert!(error.to_string().contains("requires inspection"), "{error}");
    }

    #[test]
    fn wrong_receiver_identity_prevents_host_key_learning() {
        let mut wrong = observed(BOOT_A);
        wrong.info.ecid = Some("1".into());
        let mut io = io([Some(wrong)], [Some("en7")]);
        let error = observe_and_admit_target(
            &target(),
            &payload(),
            &mut io,
            Instant::now() + Duration::from_secs(1),
            1,
        )
        .unwrap_err();
        assert!(error.to_string().contains("ECID"), "{error}");
        assert_eq!(io.calls, ["observe"]);
    }

    #[test]
    fn changed_boot_uuid_is_rejected_before_admission() {
        let mut io = io([Some(observed(BOOT_A)), Some(observed(BOOT_B))], [None]);
        let error = observe_and_admit_target(
            &target(),
            &payload(),
            &mut io,
            Instant::now() + Duration::from_secs(1),
            2,
        )
        .unwrap_err();
        assert!(error.to_string().contains("identity changed"), "{error}");
        assert_eq!(io.calls, ["observe", "interface", "retry", "observe"]);
    }

    #[test]
    fn transient_observation_and_network_absence_retry_once_identity_is_pinned() {
        let mut io = io(
            [
                None,
                Some(observed(BOOT_A)),
                Some(observed(BOOT_A)),
                Some(observed(BOOT_A)),
            ],
            [None, Some("en7"), Some("en7")],
        );
        let ready = observe_and_admit_target(
            &target(),
            &payload(),
            &mut io,
            Instant::now() + Duration::from_secs(1),
            4,
        )
        .unwrap();
        assert_eq!(ready.boot_id, BOOT_A);
        assert_eq!(ready.usb_interface, "en7");
        assert_eq!(
            ready.identity_evidence(),
            LinuxSessionEvidence {
                boot_id: BOOT_A.into(),
                receiver_protocol: 1,
                receiver_board: HARDWARE_MODEL.into(),
                receiver_ecid: format!("{ECID:x}"),
                usb_location: "0x2110000".into(),
                interface: "en7".into(),
                ssh_alias: "orchard-resize-linux-1f5e41c7da8-11111111111141118111111111111111"
                    .into(),
                retained_boot_payload_sha256: H.into(),
                boot_payload_sha256: H.into(),
                host_key_blob_sha256: "b".repeat(64),
                ssh_config_sha256: "c".repeat(64),
                known_hosts_sha256: "d".repeat(64),
            }
        );
        assert_eq!(
            io.calls,
            [
                "observe",
                "retry",
                "observe",
                "interface",
                "retry",
                "observe",
                "interface",
                "admit",
                "observe",
                "interface"
            ]
        );
    }

    #[test]
    fn receiver_is_reproved_after_ssh_admission() {
        let mut io = io(
            [Some(observed(BOOT_A)), Some(observed(BOOT_B))],
            [Some("en7")],
        );
        let error = observe_and_admit_target(
            &target(),
            &payload(),
            &mut io,
            Instant::now() + Duration::from_secs(1),
            2,
        )
        .unwrap_err();
        assert!(error.to_string().contains("identity changed"), "{error}");
        assert_eq!(io.calls, ["observe", "interface", "admit", "observe"]);
    }

    #[test]
    fn reopened_receiver_requires_the_exact_boot_and_transport_evidence() {
        let retained = LinuxSessionEvidence {
            boot_id: BOOT_A.into(),
            receiver_protocol: 1,
            receiver_board: HARDWARE_MODEL.into(),
            receiver_ecid: format!("{ECID:x}"),
            usb_location: "0x2110000".into(),
            interface: "en7".into(),
            ssh_alias: "orchard-resize-linux-1f5e41c7da8-11111111111141118111111111111111".into(),
            retained_boot_payload_sha256: H.into(),
            boot_payload_sha256: H.into(),
            host_key_blob_sha256: "b".repeat(64),
            ssh_config_sha256: "c".repeat(64),
            known_hosts_sha256: "d".repeat(64),
        };
        require_retained_identity(&retained, &retained).unwrap();

        let mut changed = retained.clone();
        let replacements: [fn(&mut LinuxSessionEvidence); 7] = [
            |e: &mut LinuxSessionEvidence| e.boot_id = BOOT_B.into(),
            |e: &mut LinuxSessionEvidence| e.usb_location = "0x2120000".into(),
            |e: &mut LinuxSessionEvidence| e.interface = "en8".into(),
            |e: &mut LinuxSessionEvidence| e.ssh_alias = "changed-alias".into(),
            |e: &mut LinuxSessionEvidence| e.host_key_blob_sha256 = "1".repeat(64),
            |e: &mut LinuxSessionEvidence| e.ssh_config_sha256 = "2".repeat(64),
            |e: &mut LinuxSessionEvidence| e.known_hosts_sha256 = "3".repeat(64),
        ];
        for replace in replacements {
            changed.clone_from(&retained);
            replace(&mut changed);
            assert_eq!(
                require_retained_identity(&retained, &changed)
                    .unwrap_err()
                    .code,
                Code::DeviceChanged
            );
        }
    }

    #[test]
    fn same_boot_reopen_reproves_the_exact_receiver_and_transport() {
        let retained = LinuxSessionEvidence {
            boot_id: BOOT_A.into(),
            receiver_protocol: 1,
            receiver_board: HARDWARE_MODEL.into(),
            receiver_ecid: format!("{ECID:x}"),
            usb_location: "0x2110000".into(),
            interface: "en7".into(),
            ssh_alias: "orchard-resize-linux-1f5e41c7da8-11111111111141118111111111111111".into(),
            retained_boot_payload_sha256: H.into(),
            boot_payload_sha256: H.into(),
            host_key_blob_sha256: "b".repeat(64),
            ssh_config_sha256: "c".repeat(64),
            known_hosts_sha256: "d".repeat(64),
        };
        let mut io = io(
            [Some(observed(BOOT_A)), Some(observed(BOOT_A))],
            [Some("en7"), Some("en7")],
        );
        let ready = reobserve_retained(
            &target(),
            &payload(),
            &retained,
            &mut io,
            Instant::now() + Duration::from_secs(1),
            2,
        )
        .unwrap();
        assert_eq!(ready.identity_evidence(), retained);
    }

    #[test]
    fn reopened_receiver_requires_a_live_observation() {
        let mut io = io([None, None], []);
        let error = observe_and_admit_target(
            &target(),
            &payload(),
            &mut io,
            Instant::now() + Duration::from_secs(1),
            2,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Timeout);
        assert_eq!(io.calls, ["observe", "retry", "observe", "retry"]);
    }

    #[test]
    fn live_reopen_key_must_match_the_retained_transaction() {
        let fixture = release_fixture(false, true);
        require_live_key_receipts(
            &fixture.keys.run_id,
            &fixture.keys.client_public.blob_sha256,
            &fixture.keys.linux_authorized_sha256,
            &fixture.keys,
        )
        .unwrap();

        let mut changed = fixture.keys.clone();
        changed.client_public.blob_sha256 = "1".repeat(64);
        assert_eq!(
            require_live_key_receipts(
                &fixture.keys.run_id,
                &fixture.keys.client_public.blob_sha256,
                &fixture.keys.linux_authorized_sha256,
                &changed,
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn linux_reopen_selection_rejects_absent_and_ambiguous_receivers() {
        let selector = linux_selector(&target()).unwrap();
        let missing =
            orchard_device::select::one(&mut TestDiscovery(Vec::new()), &selector).unwrap_err();
        assert_eq!(missing.code, Code::NoDevice);

        let first = observed(BOOT_A).device;
        let mut second = first.clone();
        second.location = "0x2120000".into();
        let ambiguous =
            orchard_device::select::one(&mut TestDiscovery(vec![first, second]), &selector)
                .unwrap_err();
        assert_eq!(ambiguous.code, Code::Ambiguous);
    }

    #[test]
    fn admitted_session_owner_keeps_the_device_lock_until_drop() {
        let temporary = tempfile::tempdir().unwrap();
        let selector = linux_selector(&target()).unwrap();
        let discovery = TestDiscovery(vec![observed(BOOT_A).device]);
        let session =
            DeviceSession::start_in(temporary.path(), discovery.clone(), &selector, None).unwrap();
        let owner = SessionOwner { session };
        let locked = DeviceSession::start_in(temporary.path(), discovery.clone(), &selector, None)
            .err()
            .unwrap();
        assert_eq!(locked.code, Code::Locked);
        drop(owner);
        DeviceSession::start_in(temporary.path(), discovery, &selector, None).unwrap();
    }

    #[test]
    fn observation_uses_one_absolute_deadline() {
        let mut io = io([Some(observed(BOOT_A))], [Some("en7")]);
        let error = observe_and_admit_target(&target(), &payload(), &mut io, Instant::now(), 10)
            .unwrap_err();
        assert_eq!(error.code, Code::Timeout);
        assert!(io.calls.is_empty());
    }

    #[test]
    fn learned_host_key_evidence_hashes_the_ed25519_blob() {
        let mut blob = Vec::new();
        blob.extend_from_slice(&11u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&32u32.to_be_bytes());
        blob.extend_from_slice(&[7u8; 32]);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
        let known_hosts = format!("orchard-resize-linux-1-11111111 ssh-ed25519 {encoded}\n");
        assert_eq!(
            learned_host_key_blob_sha256(known_hosts.as_bytes()).unwrap(),
            sha256(&blob)
        );
        assert!(learned_host_key_blob_sha256(b"alias ssh-rsa AAAA\n").is_err());
    }

    #[test]
    fn identity_evidence_files_reject_symlinks_and_path_replacement() {
        let temporary = tempfile::tempdir().unwrap();
        let target = temporary.path().join("target");
        fs::write(&target, b"target").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let link = temporary.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(read_small(&link, 1024, "identity evidence").is_err());

        let held = temporary.path().join("held");
        let replacement = temporary.path().join("replacement");
        fs::write(&held, b"first").unwrap();
        fs::write(&replacement, b"second").unwrap();
        for path in [&held, &replacement] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let error = read_small_with(&held, 1024, "identity evidence", || {
            fs::rename(&replacement, &held).unwrap();
        })
        .unwrap_err();
        assert!(error.to_string().contains("changed while it was read"));
    }

    fn targz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in files {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..107].copy_from_slice(b"0000755");
            header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            header[136..147].copy_from_slice(b"00000000000");
            header[156] = b'0';
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            header[148..156].copy_from_slice(b"        ");
            let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
            header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            tar.extend_from_slice(&header);
            tar.extend_from_slice(data);
            tar.resize(tar.len().next_multiple_of(512), 0);
        }
        tar.extend_from_slice(&[0u8; 1024]);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&tar).unwrap();
        gzip.finish().unwrap()
    }
}
