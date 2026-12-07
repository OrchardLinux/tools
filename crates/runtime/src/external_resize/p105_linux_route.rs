//! Receipt-bound P105 Linux recovery entry.
//!
//! The route builds every byte from journal-retained Orchard release
//! receipts before it sends anything. After kDFU entry, serial identity and
//! the install receiver independently prove the target and boot UUID. Only
//! then may the host learn the recovery Dropbear key.

use super::journal::{self, ContentReceipt, MemberReceipt, RunBinding, TargetBinding};
use super::transaction_keys::TransactionKeys;
use super::transport::SshTransport;
use crate::exec::Executor;
use base64::Engine;
use orchard_boards::install_env::{self, BootFiles};
use orchard_boards::release::{self, Receipt};
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::session::Session as DeviceSession;
use orchard_usb::install::{Info, Phase};
use orchard_usb::{Device, Host, Mode, System};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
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
    pub ecid: String,
    pub ecid_value: u64,
    pub board: String,
    pub boot_id: String,
    pub protocol: u64,
    pub phase: Phase,
    pub plan_sha256: Option<String>,
    pub usb_interface: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SshAdmissionEvidence {
    pub host_key_blob_sha256: String,
    pub ssh_config_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub target_ecid: String,
    pub target_board: String,
    pub boot_id: String,
    pub protocol: u64,
    pub phase: Phase,
    pub plan_sha256: Option<String>,
    pub usb_interface: String,
    pub host_key_blob_sha256: String,
    pub ssh_config_sha256: String,
    pub payload: PayloadEvidence,
}

/// Injectable boundary around receiver discovery, USB network lookup and SSH
/// admission. Production uses [`enter_and_admit`]; tests use this boundary
/// without touching USB or a host key store.
trait RouteIo {
    fn observe_receiver(&mut self, remaining: Duration) -> Result<Option<ObservedReceiver>>;
    fn resolve_interface(&mut self, device: &Device) -> Result<Option<String>>;
    fn admit_ssh(&mut self, receiver: &ValidatedReceiver) -> Result<SshAdmissionEvidence>;
    fn retry(&mut self, _remaining: Duration) {}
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
    let protocol_ecid = info
        .ecid
        .as_deref()
        .and_then(parse_ecid)
        .ok_or_else(|| format_error("the P105 receiver did not report an ECID"))?;
    let serial_ecid = device
        .identity
        .ecid
        .as_deref()
        .and_then(parse_ecid)
        .ok_or_else(|| format_error("the P105 USB serial did not report an ECID"))?;
    if protocol_ecid != target_ecid || serial_ecid != target_ecid {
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
        ecid: format!("0x{target_ecid:x}"),
        ecid_value: target_ecid,
        board: HARDWARE_MODEL.into(),
        boot_id: info.boot_id.clone(),
        protocol: info.protocol,
        phase: info.phase,
        plan_sha256: info.plan_sha256.clone(),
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
    let mut pinned: Option<(String, String, String)> = None;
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
                    target_ecid: receiver.ecid,
                    target_board: receiver.board,
                    boot_id: receiver.boot_id,
                    protocol: receiver.protocol,
                    phase: receiver.phase,
                    plan_sha256: receiver.plan_sha256,
                    usb_interface: receiver.usb_interface,
                    host_key_blob_sha256: evidence.host_key_blob_sha256.clone(),
                    ssh_config_sha256: evidence.ssh_config_sha256.clone(),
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
    executor: &Executor,
    session: &mut DeviceSession<Host>,
    binding: &RunBinding,
    keys: &TransactionKeys,
    prepared: &Prepared,
    records: &Path,
    orchard_program: &Path,
) -> Result<Ready> {
    enter_kdfu(executor, session, binding, prepared)?;
    session.wait_for(Mode::Linux, LINUX_WAIT)?;
    let mut io = LiveRouteIo {
        session,
        records,
        orchard_program,
        identity: &keys.client_private,
    };
    observe_and_admit_with(binding, prepared, &mut io)
}

struct ReceiverIdentity {
    ecid: String,
    board: String,
    boot_id: String,
}

fn validate_receiver_identity(
    target: &TargetBinding,
    observed: &ObservedReceiver,
) -> Result<ReceiverIdentity> {
    // A syntactically valid interface is supplied only to reuse the complete
    // identity validator. Network resolution itself still follows identity.
    let receiver = validate_receiver_for_target(target, observed, "en0")?;
    Ok(ReceiverIdentity {
        ecid: receiver.ecid,
        board: receiver.board,
        boot_id: receiver.boot_id,
    })
}

struct LiveRouteIo<'a> {
    session: &'a mut DeviceSession<Host>,
    records: &'a Path,
    orchard_program: &'a Path,
    identity: &'a Path,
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
        let transport = SshTransport::linux_recovery_after_identity(
            self.records,
            receiver.ecid_value,
            &receiver.boot_id,
            &receiver.usb_interface,
            self.orchard_program,
            self.identity,
        )?;
        transport.admit()?;
        let known_host = read_small(
            &transport.known_hosts,
            64 << 10,
            "learned P105 recovery host key",
        )?;
        Ok(SshAdmissionEvidence {
            host_key_blob_sha256: learned_host_key_blob_sha256(&known_host)?,
            ssh_config_sha256: sha256(&read_small(
                &transport.config,
                1 << 20,
                "P105 recovery SSH config",
            )?),
        })
    }

    fn retry(&mut self, remaining: Duration) {
        std::thread::sleep(remaining.min(Duration::from_millis(200)));
    }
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

fn read_small(path: &Path, maximum: u64, name: &str) -> Result<Vec<u8>> {
    read_small_with(path, maximum, name, || {})
}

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

fn safe_private_file(metadata: &fs::Metadata, maximum: u64) -> bool {
    metadata.file_type().is_file()
        && metadata.uid() == effective_uid()
        && metadata.nlink() == 1
        && metadata.mode() & 0o7777 == 0o600
        && metadata.len() > 0
        && metadata.len() <= maximum
}

fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn same_metadata(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    same_file(left, right)
        && left.uid() == right.uid()
        && left.nlink() == right.nlink()
        && left.mode() == right.mode()
        && left.len() == right.len()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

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
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| format_error("the learned P105 host key blob is not base64"))?;
    if blob.len() != 51
        || blob.get(0..4) != Some(11u32.to_be_bytes().as_slice())
        || blob.get(4..15) != Some(b"ssh-ed25519")
        || blob.get(15..19) != Some(32u32.to_be_bytes().as_slice())
        || base64::engine::general_purpose::STANDARD.encode(&blob) != encoded
    {
        return Err(format_error(
            "the learned P105 host key blob is not canonical Ed25519",
        ));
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
    use std::collections::VecDeque;
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const ECID: u64 = 0x1f5e41c7da8;
    const BOOT_A: &str = "11111111-1111-4111-8111-111111111111";
    const BOOT_B: &str = "22222222-2222-4222-8222-222222222222";
    const H: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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

    struct TestIo {
        observations: VecDeque<Option<ObservedReceiver>>,
        interfaces: VecDeque<Option<String>>,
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
            Ok(SshAdmissionEvidence {
                host_key_blob_sha256: "b".repeat(64),
                ssh_config_sha256: "c".repeat(64),
            })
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
            calls: Vec::new(),
        }
    }

    #[test]
    fn stale_index_release_is_rejected() {
        let retained = content("release-a.toml", H);
        let selected = Receipt {
            url: "https://example.invalid/release-b.toml".into(),
            bytes: retained.bytes,
            sha256: retained.sha256.clone(),
            expanded_bytes: None,
        };
        let error = require_receipt(&selected, &retained, "ARM release").unwrap_err();
        assert!(error.to_string().contains("retained receipt"));
    }

    #[test]
    fn swapped_release_roles_are_rejected() {
        let layer = content("platform-armv7.tar.gz", H);
        let tools = content("install-tools.tar.gz", &"b".repeat(64));
        let published_layer = Receipt {
            url: layer.url.clone(),
            bytes: layer.bytes,
            sha256: layer.sha256.clone(),
            expanded_bytes: None,
        };
        let published_tools = Receipt {
            url: tools.url.clone(),
            bytes: tools.bytes,
            sha256: tools.sha256.clone(),
            expanded_bytes: None,
        };
        assert!(require_receipt(&published_layer, &tools, "platform layer").is_err());
        assert!(require_receipt(&published_tools, &layer, "install tools").is_err());
    }

    #[test]
    fn missing_fence_and_key_are_rejected() {
        let names = [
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
        let files: Vec<(&str, &[u8])> = names.iter().map(|name| (*name, &b"X"[..])).collect();
        let tools = targz(&files);
        let device = install_env::Device {
            ecid: ECID,
            disk_file: false,
        };
        let key = format!("ssh-ed25519 {}\n", "A".repeat(68));
        let error = install_env::p105_resize_add_on_evidence(&tools, &device, &key)
            .unwrap_err()
            .to_string();
        assert!(error.contains("storage-fence"), "{error}");

        let missing_key = MemberReceipt {
            bytes: 0,
            ..member("install/authorized_keys", 0o600)
        };
        assert!(require_member(
            &missing_key,
            "install/authorized_keys",
            0o600,
            "authorized keys"
        )
        .is_err());
        let mut with_fence = files;
        with_fence.push(("storage-fence", b"fence"));
        assert!(
            install_env::p105_resize_add_on_evidence(&targz(&with_fence), &device, "")
                .unwrap_err()
                .to_string()
                .contains("public key")
        );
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
        assert!(error.to_string().contains("another ECID"), "{error}");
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
