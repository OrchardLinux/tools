//! Transaction-bound requests and private output verification for the P105
//! native recovery recipe.
use super::native_provider::{Member, Provider};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::hfs::{Kind as HfsKind, Volume};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const REQUEST_KIND: &str = "resize-hfs.native-materialize-request.v1";
const OUTPUT_KIND: &str = "resize-hfs.native-materialization.v1";
const BOOT_KIND: &str = "resize-hfs.native-boot-payload.v1";
const ROUTE: &str = "p105-resize-native";
const CLIENT_DESTINATION: &str = "/private/var/root/.ssh/authorized_keys";
const HOST_PRIVATE_DESTINATION: &str = "/private/etc/ssh/ssh_host_ed25519_key";
const HOST_PUBLIC_DESTINATION: &str = "/private/etc/ssh/ssh_host_ed25519_key.pub";
const RECOVERY_MARKER_DESTINATION: &str = "/private/etc/p105-recovery-build.json";
const CLIENT_TEMPLATE_SHA256: &str =
    "32657197eac9267aff15cc8202aca17319730b08eda5297aaeb68bcdea1ac9a6";
const CLIENT_WINDOW_OFFSET: u64 = 12_124_224;
const RECOVERY_MARKER_WINDOW_OFFSET: u64 = 24_379_456;
const RECOVERY_MARKER_BEFORE_SHA256: &str =
    "19c49e2f6ad6d6adac31bfddc360a52522c87db686c1acb97959c706969e26c3";
const RAMDISK_CONTAINER_BYTES: u64 = 33_554_524;
const RAMDISK_HFS_OFFSET: u64 = 64;
const RAMDISK_HFS_BYTES: u64 = 33_554_432;
const RAMDISK_TRAILER_BYTES: u64 = 28;
const MAX_MANIFEST: u64 = 1 << 20;
const MAX_OUTPUT_BYTES: u64 = 96 << 20;
const KEYGEN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub board: String,
    pub hardware_model: String,
    pub product: String,
    pub ios_build: String,
    pub capacity_bytes: u64,
    pub ecid: u64,
}

impl Target {
    fn validate(&self) -> Result<()> {
        if self.board != "p105"
            || self.hardware_model != "p105ap"
            || self.product != "iPad2,5"
            || self.ios_build != "13G36"
            || self.capacity_bytes != 64_000_000_000
            || self.ecid == 0
        {
            return Err(Error::new(
                Code::Format,
                "native materialization target is not the qualified P105 unit",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentReceipt {
    #[serde(rename = "bytes")]
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReceipt {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TransactionKeys {
    pub client_public_path: PathBuf,
    pub client_public_line: String,
    pub client_public_sha256: String,
    pub client_blob_sha256: String,
    pub host_private_path: PathBuf,
    pub host_private_bytes: Vec<u8>,
    pub host_public_path: PathBuf,
    pub host_public_line: String,
    pub host_public_sha256: String,
    pub host_public_blob_sha256: String,
}

impl std::fmt::Debug for TransactionKeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransactionKeys")
            .field("client_public_path", &self.client_public_path)
            .field("client_public_line", &self.client_public_line)
            .field("client_public_sha256", &self.client_public_sha256)
            .field("client_blob_sha256", &self.client_blob_sha256)
            .field("host_private_path", &self.host_private_path)
            .field("host_private_bytes", &"<redacted>")
            .field("host_public_path", &self.host_public_path)
            .field("host_public_line", &self.host_public_line)
            .field("host_public_sha256", &self.host_public_sha256)
            .field("host_public_blob_sha256", &self.host_public_blob_sha256)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub run_id: String,
    pub target: Target,
    pub sources: BTreeMap<String, SourceReceipt>,
    pub keys: TransactionKeys,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inputs {
    pub(crate) ios_kloader: Member,
    pub(crate) ibss_raw: Member,
    pub(crate) ibec_raw: Member,
    pub(crate) ramdisk: Member,
    pub(crate) devicetree_img3: Member,
    pub(crate) kernelcache_img3: Member,
    pub(crate) recovery_marker: Member,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Materialization {
    pub(crate) root: PathBuf,
    pub(crate) provider_index: orchard_boards::release::Receipt,
    pub(crate) provider_archive: orchard_boards::release::Receipt,
    pub(crate) manifest_sha256: String,
    pub(crate) request_sha256: String,
    pub(crate) client_public_sha256: String,
    pub(crate) client_blob_sha256: String,
    pub(crate) host_public_sha256: String,
    pub(crate) host_public_blob_sha256: String,
    pub(crate) host_key: Member,
    pub(crate) inputs: Inputs,
    pub(crate) boot_payload_sha256: String,
}

#[derive(Debug, Clone, Copy)]
struct Pin {
    role: &'static str,
    size: u64,
    sha256: &'static str,
}

#[derive(Clone, Copy)]
struct RamdiskContract<'a> {
    container_bytes: u64,
    hfs_offset: u64,
    hfs_bytes: u64,
    trailer_bytes: u64,
    client_window_offset: u64,
    client_template_sha256: &'a str,
    recovery_marker_offset: u64,
    recovery_marker_before_sha256: &'a str,
}

const QUALIFIED_RAMDISK: RamdiskContract<'static> = RamdiskContract {
    container_bytes: RAMDISK_CONTAINER_BYTES,
    hfs_offset: RAMDISK_HFS_OFFSET,
    hfs_bytes: RAMDISK_HFS_BYTES,
    trailer_bytes: RAMDISK_TRAILER_BYTES,
    client_window_offset: CLIENT_WINDOW_OFFSET,
    client_template_sha256: CLIENT_TEMPLATE_SHA256,
    recovery_marker_offset: RECOVERY_MARKER_WINDOW_OFFSET,
    recovery_marker_before_sha256: RECOVERY_MARKER_BEFORE_SHA256,
};

const QUALIFIED_SOURCES: [Pin; 7] = [
    Pin {
        role: "ios_kloader",
        size: 52_064,
        sha256: "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132",
    },
    Pin {
        role: "ibss_raw",
        size: 77_824,
        sha256: "e3003f7a7f42443e65aba517518941a13b0bf1a6a9f8a1af3a7570e1d4d03d21",
    },
    Pin {
        role: "ibec_raw",
        size: 282_624,
        sha256: "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9",
    },
    Pin {
        role: "base_ramdisk",
        size: 33_554_524,
        sha256: "2d9be7ee2010ccb517e9fa1b71060091d7cb7ebfae3ec69b4f2d28bab77f44e9",
    },
    Pin {
        role: "devicetree_img3",
        size: 79_984,
        sha256: "28a95dec44e4307399b8dcd0064b154ed2a4adc89cea4d4034d830dcb99215f4",
    },
    Pin {
        role: "kernelcache_img3",
        size: 10_730_204,
        sha256: "e9dd002ab8b74c97af619e6ceee608649823d9a62579a2ce4b4031abf2d8d6d2",
    },
    Pin {
        role: "recovery_marker",
        size: 2_472,
        sha256: "19c49e2f6ad6d6adac31bfddc360a52522c87db686c1acb97959c706969e26c3",
    },
];

/// The seven private local inputs accepted by the qualified P105 recipe.
/// Callers still authenticate each file immediately before materialization.
pub fn source_contract() -> BTreeMap<String, ContentReceipt> {
    QUALIFIED_SOURCES
        .iter()
        .map(|pin| {
            (
                pin.role.to_owned(),
                ContentReceipt {
                    size: pin.size,
                    sha256: pin.sha256.to_owned(),
                },
            )
        })
        .collect()
}

/// Validates both per-run keypairs. The client private key never enters this
/// interface. The native-host private key remains in private run state.
pub fn transaction_keys(
    run_id: &str,
    client_public_path: &Path,
    host_private_path: &Path,
    host_public_path: &Path,
) -> Result<TransactionKeys> {
    let suffix = run_suffix(run_id)?;
    let client_comment = format!("orchard-p105-client-{suffix}");
    let host_comment = format!("orchard-p105-host-{suffix}");
    let client_public_line = read_public_key(
        client_public_path,
        &client_comment,
        108,
        "client public key",
    )?;
    let host_public_line = read_public_key(
        host_public_path,
        &host_comment,
        106,
        "native host public key",
    )?;
    let host_private_bytes =
        read_key_file(host_private_path, 419, true, "native host private key")?;
    let derived = derive_public_key(host_private_path)?;
    let expected = public_without_comment(&host_public_line)?;
    if public_without_comment(&derived)? != expected {
        return Err(Error::new(
            Code::Format,
            "native host public key does not match its private key",
        ));
    }
    Ok(TransactionKeys {
        client_public_path: client_public_path.to_owned(),
        client_public_sha256: sha256(client_public_line.as_bytes()),
        client_blob_sha256: public_blob_sha256(&client_public_line)?,
        client_public_line,
        host_private_path: host_private_path.to_owned(),
        host_private_bytes,
        host_public_path: host_public_path.to_owned(),
        host_public_sha256: sha256(host_public_line.as_bytes()),
        host_public_blob_sha256: public_blob_sha256(&host_public_line)?,
        host_public_line,
    })
}

/// Constructs the compact mode-0600 JSON handed to the offline materializer.
/// Every local input is read and authenticated while this request is made.
pub fn request(
    provider: &Provider,
    run_id: &str,
    target: Target,
    sources: BTreeMap<String, SourceReceipt>,
    keys: TransactionKeys,
) -> Result<Request> {
    request_with_pins(provider, run_id, target, sources, keys, &QUALIFIED_SOURCES)
}

fn request_with_pins(
    provider: &Provider,
    run_id: &str,
    target: Target,
    sources: BTreeMap<String, SourceReceipt>,
    keys: TransactionKeys,
    pins: &[Pin],
) -> Result<Request> {
    target.validate()?;
    let suffix = run_suffix(run_id)?;
    verify_sources(&sources, pins)?;
    validate_retained_keys(run_id, &keys)?;
    let source_json: BTreeMap<_, _> = sources
        .iter()
        .map(|(role, receipt)| {
            Ok((
                role.clone(),
                RequestSource {
                    path: utf8_absolute(&receipt.path, "native source")?,
                    size: receipt.size,
                    sha256: receipt.sha256.clone(),
                },
            ))
        })
        .collect::<Result<_>>()?;
    let document = RequestDocument {
        kind: REQUEST_KIND.into(),
        schema: 1,
        run_id: run_id.into(),
        provider: RequestProvider {
            repository: provider.source_repository.clone(),
            revision: provider.source_revision.clone(),
            index_sha256: provider.index.sha256.clone(),
            archive_sha256: provider.archive.sha256.clone(),
            manifest_sha256: provider.manifest_sha256.clone(),
            launch_contract_sha256: provider.launch.sha256().into(),
            recipe_sha256: provider.recipe.sha256.clone(),
        },
        client_public_key_path: utf8_absolute(&keys.client_public_path, "client public key")?,
        native_host_private_key_path: utf8_absolute(
            &keys.host_private_path,
            "native host private key",
        )?,
        target: target.clone(),
        sources: source_json,
        keys: RequestKeys {
            client_public: RequestClientKey {
                sha256: keys.client_public_sha256.clone(),
                blob_sha256: keys.client_blob_sha256.clone(),
                comment: format!("orchard-p105-client-{suffix}"),
                size: 108,
            },
            native_host_private: RequestHostKey {
                public_sha256: keys.host_public_sha256.clone(),
                public_blob_sha256: keys.host_public_blob_sha256.clone(),
                public_comment: format!("orchard-p105-host-{suffix}"),
                private_bytes: 419,
                public_bytes: 106,
            },
        },
    };
    let bytes = serde_json::to_vec(&document).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native materialization request cannot be encoded: {error}"),
        )
    })?;
    Ok(Request {
        sha256: sha256(&bytes),
        bytes,
        run_id: run_id.into(),
        target,
        sources,
        keys,
    })
}

#[derive(Serialize)]
struct RequestDocument {
    kind: String,
    schema: u32,
    run_id: String,
    provider: RequestProvider,
    client_public_key_path: String,
    native_host_private_key_path: String,
    target: Target,
    sources: BTreeMap<String, RequestSource>,
    keys: RequestKeys,
}

#[derive(Serialize)]
struct RequestProvider {
    repository: String,
    revision: String,
    index_sha256: String,
    archive_sha256: String,
    manifest_sha256: String,
    launch_contract_sha256: String,
    recipe_sha256: String,
}

#[derive(Serialize)]
struct RequestSource {
    path: String,
    #[serde(rename = "bytes")]
    size: u64,
    sha256: String,
}

#[derive(Serialize)]
struct RequestKeys {
    client_public: RequestClientKey,
    native_host_private: RequestHostKey,
}

#[derive(Serialize)]
struct RequestClientKey {
    sha256: String,
    blob_sha256: String,
    comment: String,
    #[serde(rename = "bytes")]
    size: u64,
}

#[derive(Serialize)]
struct RequestHostKey {
    public_sha256: String,
    public_blob_sha256: String,
    public_comment: String,
    private_bytes: u64,
    public_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputManifest {
    kind: String,
    schema: u32,
    provider: OutputProvider,
    request_sha256: String,
    route: OutputRoute,
    target: Target,
    keys: OutputKeys,
    ramdisk: OutputRamdisk,
    sources: BTreeMap<String, ContentReceipt>,
    files: Vec<OutputFile>,
    boot_payload_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputProvider {
    repository: String,
    revision: String,
    index_sha256: String,
    archive_sha256: String,
    manifest_sha256: String,
    launch_contract_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OutputRoute {
    name: String,
    protocol: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputKeys {
    client_public: OutputClientKey,
    host_public: OutputHostPublic,
    host_private: OutputHostPrivate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputClientKey {
    algorithm: String,
    sha256: String,
    blob_sha256: String,
    comment: String,
    destination: String,
    uid: u32,
    gid: u32,
    mode: String,
    #[serde(rename = "bytes")]
    size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputHostPublic {
    algorithm: String,
    sha256: String,
    blob_sha256: String,
    member: String,
    #[serde(rename = "bytes")]
    size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputHostPrivate {
    placement: String,
    path: String,
    #[serde(rename = "bytes")]
    size: u64,
    exported: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputRamdisk {
    member: String,
    format: String,
    base_source: String,
    hfs_base_offset: u64,
    hfs_bytes: u64,
    changed_ranges: Vec<ChangedRange>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedRange {
    role: String,
    offset: u64,
    #[serde(rename = "bytes")]
    size: u64,
    before_sha256: String,
    after_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputFile {
    path: String,
    #[serde(rename = "bytes")]
    size: u64,
    mode: String,
    sha256: String,
}

/// Verifies a materializer output directory and returns only authenticated
/// receipts. The directory remains transaction-private and must already be
/// atomically published by the materializer.
pub fn verify(provider: &Provider, request: &Request, output: &Path) -> Result<Materialization> {
    verify_with_pins(
        provider,
        request,
        output,
        &QUALIFIED_SOURCES,
        QUALIFIED_RAMDISK,
        true,
    )
}

fn verify_with_pins(
    provider: &Provider,
    request: &Request,
    output: &Path,
    pins: &[Pin],
    ramdisk_contract: RamdiskContract<'_>,
    require_qualified_ibec: bool,
) -> Result<Materialization> {
    verify_request_with_pins(provider, request, pins)?;
    require_directory(output, 0o700, "native materialization root")?;
    let manifest_path = output.join("MANIFEST.json");
    let manifest_bytes = read_exact_file(
        &manifest_path,
        0o600,
        1,
        MAX_MANIFEST,
        "native materialization manifest",
    )?;
    let manifest_sha256 = sha256(&manifest_bytes);
    let manifest: OutputManifest = serde_json::from_slice(&manifest_bytes).map_err(|_| {
        Error::new(
            Code::Format,
            "native materialization manifest is not valid canonical JSON",
        )
    })?;
    verify_output_header(&manifest, provider, request, ramdisk_contract)?;
    let inventory = verify_output_inventory(output, &manifest.files)?;
    let host_key = required_member(
        &inventory.members,
        "etc/ssh/ssh_host_ed25519_key.pub",
        0o644,
        "native host public key",
    )?;
    let inputs = Inputs {
        ios_kloader: required_member(
            &inventory.members,
            "inputs/kloader",
            0o755,
            "native iOS kloader",
        )?,
        ibss_raw: required_member(
            &inventory.members,
            "inputs/iBSS.raw",
            0o644,
            "native raw iBSS",
        )?,
        ibec_raw: required_member(
            &inventory.members,
            "inputs/iBEC.raw",
            0o644,
            "native raw iBEC",
        )?,
        ramdisk: required_member(
            &inventory.members,
            "inputs/ramdisk.dmg",
            0o600,
            "native private ramdisk",
        )?,
        devicetree_img3: required_member(
            &inventory.members,
            "inputs/devicetree.img3",
            0o644,
            "native device tree",
        )?,
        kernelcache_img3: required_member(
            &inventory.members,
            "inputs/kernelcache.img3",
            0o644,
            "native kernelcache",
        )?,
        recovery_marker: required_member(
            &inventory.members,
            "inputs/recovery-marker",
            0o644,
            "native recovery marker",
        )?,
    };
    if inventory.members.len() != 8 || inventory.contents.len() != 8 {
        return Err(Error::new(
            Code::Format,
            "native materialization contains files outside its canonical inventory",
        ));
    }
    verify_fixed_members(&inputs, pins, require_qualified_ibec)?;
    let host_bytes = inventory
        .contents
        .get(&host_key.path)
        .expect("verified inventory has host key bytes");
    if host_bytes != request.keys.host_public_line.as_bytes()
        || host_key.bytes != 106
        || host_key.sha256 != request.keys.host_public_sha256
    {
        return Err(Error::new(
            Code::Format,
            "materialized host public key differs from the transaction key",
        ));
    }
    let ramdisk_bytes = inventory
        .contents
        .get(&inputs.ramdisk.path)
        .expect("verified inventory has ramdisk bytes");
    let recovery_marker_bytes = inventory
        .contents
        .get(&inputs.recovery_marker.path)
        .expect("verified inventory has recovery marker bytes");
    require_member_bytes(&inputs.ramdisk, &ramdisk_bytes, "native private ramdisk")?;
    require_member_bytes(
        &inputs.recovery_marker,
        &recovery_marker_bytes,
        "native recovery marker",
    )?;
    let base = request
        .sources
        .get("base_ramdisk")
        .ok_or_else(|| Error::new(Code::Format, "materialization request has no base ramdisk"))?;
    let base_bytes = read_exact_file(
        &base.path,
        0o600,
        base.size,
        base.size,
        "native base ramdisk",
    )?;
    if sha256(&base_bytes) != base.sha256 {
        return Err(Error::new(
            Code::Format,
            "native base ramdisk changed while materialization was verified",
        ));
    }
    verify_changed_ranges(
        &manifest.ramdisk,
        &base_bytes,
        ramdisk_bytes,
        recovery_marker_bytes,
        request,
        ramdisk_contract,
    )?;
    verify_hfs(
        ramdisk_bytes,
        recovery_marker_bytes,
        request,
        ramdisk_contract,
    )?;
    let boot_payload_sha256 = boot_payload_hash(provider, request, &inputs)?;
    if manifest.boot_payload_sha256 != boot_payload_sha256 {
        return Err(Error::new(
            Code::Format,
            "native boot payload digest differs from its canonical receipts",
        ));
    }
    Ok(Materialization {
        root: output.to_owned(),
        provider_index: provider.index.clone(),
        provider_archive: provider.archive.clone(),
        manifest_sha256,
        request_sha256: request.sha256.clone(),
        client_public_sha256: request.keys.client_public_sha256.clone(),
        client_blob_sha256: request.keys.client_blob_sha256.clone(),
        host_public_sha256: request.keys.host_public_sha256.clone(),
        host_public_blob_sha256: request.keys.host_public_blob_sha256.clone(),
        host_key,
        inputs,
        boot_payload_sha256,
    })
}

fn require_member_bytes(member: &Member, bytes: &[u8], name: &str) -> Result<()> {
    if member.bytes != bytes.len() as u64 || member.sha256 != sha256(bytes) {
        return Err(Error::new(
            Code::Format,
            format!("materialized {name} changed while it was verified"),
        ));
    }
    Ok(())
}

/// Reauthenticates the canonical request and every retained local input before
/// provider code is allowed to run.
pub(super) fn verify_request(provider: &Provider, request: &Request) -> Result<()> {
    verify_request_with_pins(provider, request, &QUALIFIED_SOURCES)
}

fn verify_request_with_pins(provider: &Provider, request: &Request, pins: &[Pin]) -> Result<()> {
    let reconstructed = request_with_pins(
        provider,
        &request.run_id,
        request.target.clone(),
        request.sources.clone(),
        request.keys.clone(),
        pins,
    )?;
    if request.sha256 != sha256(&request.bytes)
        || request.sha256 != reconstructed.sha256
        || request.bytes != reconstructed.bytes
    {
        return Err(Error::new(
            Code::Format,
            "native materialization request differs from its canonical retained bytes",
        ));
    }
    Ok(())
}

fn verify_output_header(
    manifest: &OutputManifest,
    provider: &Provider,
    request: &Request,
    ramdisk_contract: RamdiskContract<'_>,
) -> Result<()> {
    let suffix = run_suffix(&request.run_id)?;
    if manifest.kind != OUTPUT_KIND
        || manifest.schema != 1
        || manifest.request_sha256 != request.sha256
        || manifest.route.name != ROUTE
        || manifest.route.protocol != 1
        || manifest.target != request.target
        || manifest.provider.repository != provider.source_repository
        || manifest.provider.revision != provider.source_revision
        || manifest.provider.index_sha256 != provider.index.sha256
        || manifest.provider.archive_sha256 != provider.archive.sha256
        || manifest.provider.manifest_sha256 != provider.manifest_sha256
        || manifest.provider.launch_contract_sha256 != provider.launch.sha256()
    {
        return Err(Error::new(
            Code::Format,
            "native materialization is bound to another provider, request, route, or target",
        ));
    }
    let client = &manifest.keys.client_public;
    let host = &manifest.keys.host_public;
    let private = &manifest.keys.host_private;
    if client.algorithm != "ssh-ed25519"
        || client.sha256 != request.keys.client_public_sha256
        || client.blob_sha256 != request.keys.client_blob_sha256
        || client.comment != format!("orchard-p105-client-{suffix}")
        || client.destination != CLIENT_DESTINATION
        || client.uid != 0
        || client.gid != 0
        || client.mode != "0600"
        || client.size != 108
        || host.algorithm != "ssh-ed25519"
        || host.sha256 != request.keys.host_public_sha256
        || host.blob_sha256 != request.keys.host_public_blob_sha256
        || host.member != "etc/ssh/ssh_host_ed25519_key.pub"
        || host.size != 106
        || private.placement != "ramdisk-only"
        || private.path != HOST_PRIVATE_DESTINATION
        || private.size != 419
        || private.exported
    {
        return Err(Error::new(
            Code::Format,
            "native materialization key contract differs from the transaction",
        ));
    }
    if manifest.ramdisk.member != "inputs/ramdisk.dmg"
        || manifest.ramdisk.format != "img3-hfs-plus"
        || manifest.ramdisk.base_source != "base_ramdisk"
        || manifest.ramdisk.hfs_base_offset != ramdisk_contract.hfs_offset
        || manifest.ramdisk.hfs_bytes != ramdisk_contract.hfs_bytes
        || request
            .sources
            .get("base_ramdisk")
            .map_or(0, |receipt| receipt.size)
            != ramdisk_contract.container_bytes
        || ramdisk_contract
            .hfs_offset
            .checked_add(ramdisk_contract.hfs_bytes)
            .and_then(|size| size.checked_add(ramdisk_contract.trailer_bytes))
            != Some(ramdisk_contract.container_bytes)
    {
        return Err(Error::new(
            Code::Format,
            "native materialization ramdisk contract is invalid",
        ));
    }
    let expected_sources: BTreeMap<_, _> = request
        .sources
        .iter()
        .map(|(role, receipt)| {
            (
                role.clone(),
                ContentReceipt {
                    size: receipt.size,
                    sha256: receipt.sha256.clone(),
                },
            )
        })
        .collect();
    if manifest.sources != expected_sources {
        return Err(Error::new(
            Code::Format,
            "native materialization source receipts differ from its request",
        ));
    }
    Ok(())
}

struct VerifiedInventory {
    members: BTreeMap<String, Member>,
    contents: BTreeMap<String, Vec<u8>>,
}

fn verify_output_inventory(output: &Path, files: &[OutputFile]) -> Result<VerifiedInventory> {
    if files.len() != 8 {
        return Err(Error::new(
            Code::Format,
            "native materialization manifest has another file count",
        ));
    }
    let mut inventory = BTreeMap::new();
    let mut contents = BTreeMap::new();
    let mut expected_directories = BTreeSet::new();
    for (index, file) in files.iter().enumerate() {
        if !plain_relative_path(&file.path)
            || file.path == "MANIFEST.json"
            || !full_sha256(&file.sha256)
            || file.size == 0
            || file.size > MAX_OUTPUT_BYTES
        {
            return Err(Error::new(
                Code::Format,
                format!("native materialization file entry {index} has invalid metadata"),
            ));
        }
        let mode = parse_mode(&file.mode)?;
        let bytes = read_exact_file(
            &output.join(&file.path),
            mode,
            file.size,
            file.size,
            "native materialization output file",
        )?;
        if sha256(&bytes) != file.sha256
            || contents.insert(file.path.clone(), bytes).is_some()
            || inventory
                .insert(
                    file.path.clone(),
                    Member {
                        path: file.path.clone(),
                        bytes: file.size,
                        mode,
                        sha256: file.sha256.clone(),
                    },
                )
                .is_some()
        {
            return Err(Error::new(
                Code::Format,
                format!("native materialization file entry {index} differs from its receipt"),
            ));
        }
        add_parents(&file.path, &mut expected_directories);
    }
    let mut found_files = BTreeSet::new();
    let mut found_directories = BTreeSet::new();
    let mut pending = vec![(output.to_owned(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        for entry in
            fs::read_dir(&directory).context("inspect native materialization output directory")?
        {
            let entry = entry.context("read native materialization output entry")?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| Error::new(Code::Format, "native output name is not UTF-8"))?;
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = fs::symlink_metadata(entry.path())
                .context("inspect native materialization output entry")?;
            if metadata.file_type().is_symlink() {
                return Err(Error::new(
                    Code::Format,
                    "native materialization contains a symbolic link",
                ));
            }
            if metadata.file_type().is_dir() {
                if !expected_directories.contains(&relative)
                    || !found_directories.insert(relative.clone())
                    || !owned_by_user(&metadata)
                    || !mode_is(&metadata, 0o700)
                {
                    return Err(Error::new(
                        Code::Format,
                        "native materialization has an unsafe output directory",
                    ));
                }
                pending.push((entry.path(), relative));
            } else if metadata.file_type().is_file() {
                if relative == "MANIFEST.json" {
                    continue;
                }
                if !inventory.contains_key(&relative) || !found_files.insert(relative.clone()) {
                    return Err(Error::new(
                        Code::Format,
                        "native materialization has an unlisted output file",
                    ));
                }
            } else {
                return Err(Error::new(
                    Code::Format,
                    "native materialization contains a special file",
                ));
            }
        }
    }
    if found_files != inventory.keys().cloned().collect()
        || found_directories != expected_directories
    {
        return Err(Error::new(
            Code::Format,
            "native materialization inventory is incomplete",
        ));
    }
    Ok(VerifiedInventory {
        members: inventory,
        contents,
    })
}

fn required_member(
    inventory: &BTreeMap<String, Member>,
    path: &str,
    mode: u32,
    name: &str,
) -> Result<Member> {
    let member = inventory.get(path).ok_or_else(|| {
        Error::new(
            Code::Format,
            format!("native materialization has no {name}"),
        )
    })?;
    if member.mode != mode {
        return Err(Error::new(
            Code::Format,
            format!("native materialization {name} has the wrong mode"),
        ));
    }
    Ok(member.clone())
}

fn verify_fixed_members(inputs: &Inputs, pins: &[Pin], require_qualified_ibec: bool) -> Result<()> {
    let members = [
        ("ios_kloader", &inputs.ios_kloader),
        ("ibss_raw", &inputs.ibss_raw),
        ("ibec_raw", &inputs.ibec_raw),
        ("devicetree_img3", &inputs.devicetree_img3),
        ("kernelcache_img3", &inputs.kernelcache_img3),
    ];
    for (role, member) in members {
        let pin = pins
            .iter()
            .find(|pin| pin.role == role)
            .ok_or_else(|| Error::new(Code::Format, "native material pin set is incomplete"))?;
        if member.bytes != pin.size || member.sha256 != pin.sha256 {
            return Err(Error::new(
                Code::Format,
                format!("native materialization {role} differs from its qualified receipt"),
            ));
        }
    }
    if require_qualified_ibec {
        let ibec = pins
            .iter()
            .find(|pin| pin.role == "ibec_raw")
            .expect("qualified iBEC pin");
        if ibec.size != 282_624
            || ibec.sha256 != "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
        {
            return Err(Error::new(
                Code::Format,
                "native material pin set does not contain the qualified raw iBEC",
            ));
        }
    }
    Ok(())
}

fn verify_changed_ranges(
    ramdisk: &OutputRamdisk,
    base: &[u8],
    materialized: &[u8],
    recovery_marker: &[u8],
    request: &Request,
    contract: RamdiskContract<'_>,
) -> Result<()> {
    if base.len() != materialized.len()
        || base.len() as u64 != contract.container_bytes
        || ramdisk.hfs_base_offset != contract.hfs_offset
        || ramdisk.hfs_bytes != contract.hfs_bytes
    {
        return Err(Error::new(
            Code::Format,
            "materialized ramdisk size differs from its qualified base",
        ));
    }
    let marker_source = request.sources.get("recovery_marker").ok_or_else(|| {
        Error::new(
            Code::Format,
            "materialization request has no recovery marker source",
        )
    })?;
    let base_marker = read_exact_file(
        &marker_source.path,
        0o600,
        marker_source.size,
        marker_source.size,
        "native recovery marker source",
    )?;
    if recovery_marker.len() != base_marker.len()
        || sha256(&base_marker) != contract.recovery_marker_before_sha256
    {
        return Err(Error::new(
            Code::Format,
            "materialized recovery marker has another source window",
        ));
    }
    verify_recovery_marker(
        &base_marker,
        recovery_marker,
        &request.keys.host_public_sha256,
    )?;
    if ramdisk.changed_ranges.len() != 4 {
        return Err(Error::new(
            Code::Format,
            "materialized ramdisk has another changed-range count",
        ));
    }
    let mut ranges: Vec<_> = ramdisk.changed_ranges.iter().collect();
    ranges.sort_by_key(|range| range.offset);
    let mut previous_end = 0usize;
    let mut seen = BTreeSet::new();
    for range in ranges {
        let (fixed_offset, after, expected_before, private) = match range.role.as_str() {
            "client_authorized_key" => (
                Some(contract.client_window_offset),
                request.keys.client_public_line.as_bytes(),
                Some(contract.client_template_sha256),
                false,
            ),
            "native_host_private_key" => {
                (None, request.keys.host_private_bytes.as_slice(), None, true)
            }
            "native_host_public_key" => {
                (None, request.keys.host_public_line.as_bytes(), None, false)
            }
            "recovery_marker" => (
                Some(contract.recovery_marker_offset),
                recovery_marker,
                Some(contract.recovery_marker_before_sha256),
                false,
            ),
            _ => {
                return Err(Error::new(
                    Code::Format,
                    "materialized ramdisk has an unknown changed role",
                ));
            }
        };
        if !seen.insert(range.role.as_str())
            || fixed_offset.is_some_and(|offset| range.offset != offset)
            || range.size != after.len() as u64
            || !full_sha256(&range.before_sha256)
            || expected_before.is_some_and(|digest| range.before_sha256 != digest)
            || (private && range.after_sha256.is_some())
            || (!private && range.after_sha256.as_deref() != Some(sha256(after).as_str()))
        {
            return Err(Error::new(
                Code::Format,
                "materialized ramdisk has an invalid changed range",
            ));
        }
        let start = usize::try_from(range.offset)
            .map_err(|_| Error::new(Code::TooLarge, "ramdisk changed offset is too large"))?;
        let end = start
            .checked_add(after.len())
            .filter(|end| *end <= base.len())
            .ok_or_else(|| {
                Error::new(Code::Format, "ramdisk changed range is outside the image")
            })?;
        let hfs_start = usize::try_from(contract.hfs_offset)
            .map_err(|_| Error::new(Code::TooLarge, "ramdisk HFS offset is too large"))?;
        let hfs_end = usize::try_from(contract.hfs_offset + contract.hfs_bytes)
            .map_err(|_| Error::new(Code::TooLarge, "ramdisk HFS span is too large"))?;
        if start < previous_end
            || start < hfs_start
            || end > hfs_end
            || base[previous_end..start] != materialized[previous_end..start]
            || sha256(&base[start..end]) != range.before_sha256
            || (!private
                && range.after_sha256.as_deref()
                    != Some(sha256(&materialized[start..end]).as_str()))
            || materialized.get(start..end) != Some(after)
        {
            return Err(Error::new(
                Code::Format,
                "materialized ramdisk changed range does not describe its bytes",
            ));
        }
        previous_end = end;
    }
    if base[previous_end..] != materialized[previous_end..] {
        return Err(Error::new(
            Code::Format,
            "materialized ramdisk changed bytes outside its declared key windows",
        ));
    }
    Ok(())
}

fn verify_recovery_marker(base: &[u8], updated: &[u8], host_sha256: &str) -> Result<()> {
    if !full_sha256(host_sha256) || base.len() != updated.len() {
        return Err(Error::new(
            Code::Format,
            "materialized recovery marker has invalid dimensions",
        ));
    }
    let base_value: serde_json::Value = serde_json::from_slice(base)
        .map_err(|_| Error::new(Code::Format, "base recovery marker is not valid JSON"))?;
    let updated_value: serde_json::Value = serde_json::from_slice(updated).map_err(|_| {
        Error::new(
            Code::Format,
            "materialized recovery marker is not valid JSON",
        )
    })?;
    let old = base_value
        .get("host_key_public_sha256")
        .and_then(serde_json::Value::as_str)
        .filter(|value| full_sha256(value))
        .ok_or_else(|| {
            Error::new(
                Code::Format,
                "base recovery marker has no canonical host-key digest",
            )
        })?;
    let mut expected_value = base_value.clone();
    expected_value["host_key_public_sha256"] = serde_json::Value::String(host_sha256.into());
    if updated_value != expected_value {
        return Err(Error::new(
            Code::Format,
            "materialized recovery marker changed fields outside its host-key digest",
        ));
    }
    let offsets: Vec<_> = base
        .windows(old.len())
        .enumerate()
        .filter_map(|(offset, window)| (window == old.as_bytes()).then_some(offset))
        .collect();
    if offsets.len() != 1 {
        return Err(Error::new(
            Code::Format,
            "base recovery marker host-key digest is not unique",
        ));
    }
    let mut expected_bytes = base.to_vec();
    expected_bytes[offsets[0]..offsets[0] + old.len()].copy_from_slice(host_sha256.as_bytes());
    if updated != expected_bytes {
        return Err(Error::new(
            Code::Format,
            "materialized recovery marker is not the canonical fixed-window update",
        ));
    }
    Ok(())
}

fn verify_hfs(
    ramdisk: &[u8],
    recovery_marker: &[u8],
    request: &Request,
    contract: RamdiskContract<'_>,
) -> Result<()> {
    let disk = ramdisk;
    let mut volume = Volume::open(disk, contract.hfs_offset).map_err(|_| {
        Error::new(
            Code::Format,
            "materialized ramdisk is not the qualified HFS image",
        )
    })?;
    let mut file = |path: &str, name: &str| {
        let entry = volume.file_entry(path).map_err(|_| {
            Error::new(
                Code::Format,
                format!("materialized ramdisk {name} cannot be read"),
            )
        })?;
        let HfsKind::File(data) = entry.kind else {
            return Err(Error::new(
                Code::Format,
                format!("materialized ramdisk {name} is not a file"),
            ));
        };
        Ok((entry.meta, data))
    };
    let (client_meta, client) = file(CLIENT_DESTINATION, "authorized_keys")?;
    require_hfs_meta(&client_meta, 0o600, "authorized_keys")?;
    if client != request.keys.client_public_line.as_bytes() {
        return Err(Error::new(
            Code::Format,
            "materialized authorized_keys differs from the client public key",
        ));
    }
    let (host_private_meta, host_private) = file(HOST_PRIVATE_DESTINATION, "host private key")?;
    require_hfs_meta(&host_private_meta, 0o600, "native host private key")?;
    if host_private != request.keys.host_private_bytes
        || !contains(&host_private, b"-----BEGIN OPENSSH PRIVATE KEY-----")
        || host_private.len() != 419
    {
        return Err(Error::new(
            Code::Format,
            "materialized native host private key differs from private run state",
        ));
    }
    let (host_public_meta, host_public) = file(HOST_PUBLIC_DESTINATION, "host public key")?;
    require_hfs_meta(&host_public_meta, 0o644, "native host public key")?;
    if host_public != request.keys.host_public_line.as_bytes() || host_public.len() != 106 {
        return Err(Error::new(
            Code::Format,
            "materialized native host public key differs from its keypair",
        ));
    }
    let (marker_meta, marker) = file(RECOVERY_MARKER_DESTINATION, "recovery marker")?;
    require_hfs_meta(&marker_meta, 0o444, "native recovery marker")?;
    if marker != recovery_marker {
        return Err(Error::new(
            Code::Format,
            "materialized HFS recovery marker differs from its output member",
        ));
    }

    // The fixed-range proof above established that these are the only mutable
    // windows. Whole-container counts bind each one to exactly one HFS file.
    require_unique_occurrence(
        ramdisk,
        &request.keys.host_private_bytes,
        "native host private key",
    )?;
    require_unique_occurrence(
        ramdisk,
        request.keys.client_public_line.as_bytes(),
        "client public key",
    )?;
    require_unique_occurrence(
        ramdisk,
        request.keys.host_public_line.as_bytes(),
        "native host public key",
    )?;
    require_unique_occurrence(ramdisk, recovery_marker, "native recovery marker")?;
    Ok(())
}

fn require_hfs_meta(meta: &orchard_formats::hfs::Meta, mode: u16, name: &str) -> Result<()> {
    if meta.owner != 0 || meta.group != 0 || meta.mode & 0o7777 != mode {
        return Err(Error::new(
            Code::Format,
            format!("materialized {name} has unsafe HFS ownership or mode"),
        ));
    }
    Ok(())
}

pub(crate) fn boot_payload_hash(
    provider: &Provider,
    request: &Request,
    inputs: &Inputs,
) -> Result<String> {
    let members = BTreeMap::from([
        ("devicetree_img3", &inputs.devicetree_img3),
        ("ibec_raw", &inputs.ibec_raw),
        ("ibss_raw", &inputs.ibss_raw),
        ("ios_kloader", &inputs.ios_kloader),
        ("kernelcache_img3", &inputs.kernelcache_img3),
        ("ramdisk", &inputs.ramdisk),
        ("recovery_marker", &inputs.recovery_marker),
    ]);
    let members: BTreeMap<_, _> = members
        .into_iter()
        .map(|(name, member)| {
            (
                name,
                serde_json::json!({
                    "path": member.path,
                    "bytes": member.bytes,
                    "mode": member.mode,
                    "sha256": member.sha256,
                }),
            )
        })
        .collect();
    let value = serde_json::json!({
        "kind": BOOT_KIND,
        "schema": 1,
        "route": {"name": ROUTE, "protocol": 1},
        "provider": {
            "archive_sha256": provider.archive.sha256,
            "manifest_sha256": provider.manifest_sha256,
            "repository": provider.source_repository,
            "revision": provider.source_revision,
        },
        "launch_contract_sha256": provider.launch.sha256(),
        "target": {
            "board": request.target.board,
            "hardware_model": request.target.hardware_model,
            "product": request.target.product,
            "ios_build": request.target.ios_build,
            "ecid": format!("0x{:x}", request.target.ecid),
            "capacity_bytes": request.target.capacity_bytes,
        },
        "client_public_key_sha256": request.keys.client_public_sha256,
        "host_public_key_sha256": request.keys.host_public_sha256,
        "members": members,
    });
    let bytes = serde_json::to_vec(&canonical(value))
        .map_err(|_| Error::new(Code::Format, "native boot payload cannot be encoded"))?;
    Ok(sha256(&bytes))
}

fn canonical(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.into_iter().map(canonical).collect())
        }
        serde_json::Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical(value));
            }
            serde_json::Value::Object(ordered)
        }
        value => value,
    }
}

fn verify_sources(sources: &BTreeMap<String, SourceReceipt>, pins: &[Pin]) -> Result<()> {
    if sources.len() != pins.len() {
        return Err(Error::new(
            Code::Format,
            "native materialization source set has another size",
        ));
    }
    for pin in pins {
        let source = sources.get(pin.role).ok_or_else(|| {
            Error::new(
                Code::Format,
                format!("native materialization lacks source {}", pin.role),
            )
        })?;
        if source.size != pin.size || source.sha256 != pin.sha256 {
            return Err(Error::new(
                Code::Format,
                format!(
                    "native materialization source {} has another receipt",
                    pin.role
                ),
            ));
        }
        let bytes = read_exact_file(&source.path, 0o600, source.size, source.size, pin.role)?;
        if sha256(&bytes) != source.sha256 {
            return Err(Error::new(
                Code::Format,
                format!("native materialization source {} changed", pin.role),
            ));
        }
    }
    Ok(())
}

fn validate_retained_keys(run_id: &str, keys: &TransactionKeys) -> Result<()> {
    let live = transaction_keys(
        run_id,
        &keys.client_public_path,
        &keys.host_private_path,
        &keys.host_public_path,
    )?;
    if &live != keys {
        return Err(Error::new(
            Code::Format,
            "native transaction key files changed after admission",
        ));
    }
    Ok(())
}

fn run_suffix(run_id: &str) -> Result<String> {
    if run_id.len() != 36
        || run_id.as_bytes().get(8) != Some(&b'-')
        || run_id.as_bytes().get(13) != Some(&b'-')
        || run_id.as_bytes().get(18) != Some(&b'-')
        || run_id.as_bytes().get(23) != Some(&b'-')
        || run_id.bytes().enumerate().any(|(index, byte)| {
            !matches!(index, 8 | 13 | 18 | 23)
                && (!byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
        })
    {
        return Err(Error::new(
            Code::Format,
            "native materialization run ID is not a canonical lowercase UUID",
        ));
    }
    Ok(run_id
        .bytes()
        .filter(|byte| *byte != b'-')
        .take(6)
        .map(char::from)
        .collect())
}

fn read_public_key(path: &Path, comment: &str, size: usize, name: &str) -> Result<String> {
    let bytes = read_key_file(path, size, false, name)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Error::new(Code::Format, format!("{name} is not UTF-8")))?;
    validate_public_line(&text, comment, size, name)?;
    Ok(text)
}

fn validate_public_line(text: &str, comment: &str, size: usize, name: &str) -> Result<()> {
    let mut words = text.trim_end_matches('\n').split(' ');
    let algorithm = words.next();
    let data = words.next();
    let seen_comment = words.next();
    let valid_data = data.is_some_and(|data| {
        data.len() == 68
            && data
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
    });
    if text.len() != size
        || !text.ends_with('\n')
        || algorithm != Some("ssh-ed25519")
        || !valid_data
        || seen_comment != Some(comment)
        || words.next().is_some()
    {
        return Err(Error::new(
            Code::Format,
            format!("{name} is not the exact transaction ed25519 public line"),
        ));
    }
    public_blob(text).map_err(|_| {
        Error::new(
            Code::Format,
            format!("{name} has an invalid SSH Ed25519 public blob"),
        )
    })?;
    Ok(())
}

fn public_blob(line: &str) -> Result<Vec<u8>> {
    let mut words = line.split_whitespace();
    if words.next() != Some("ssh-ed25519") {
        return Err(Error::new(
            Code::Format,
            "transaction public key algorithm is invalid",
        ));
    }
    let encoded = words.next().unwrap_or_default();
    let blob = BASE64.decode(encoded).map_err(|_| {
        Error::new(
            Code::Format,
            "transaction public key blob is not canonical base64",
        )
    })?;
    if blob.len() != 51
        || blob.get(0..4) != Some(11u32.to_be_bytes().as_slice())
        || blob.get(4..15) != Some(b"ssh-ed25519")
        || blob.get(15..19) != Some(32u32.to_be_bytes().as_slice())
        || BASE64.encode(&blob) != encoded
    {
        return Err(Error::new(
            Code::Format,
            "transaction public key is not an exact Ed25519 SSH blob",
        ));
    }
    Ok(blob)
}

fn public_blob_sha256(line: &str) -> Result<String> {
    Ok(sha256(&public_blob(line)?))
}

fn public_without_comment(line: &str) -> Result<String> {
    let mut words = line.split_whitespace();
    let algorithm = words.next().unwrap_or_default();
    let data = words.next().unwrap_or_default();
    if algorithm != "ssh-ed25519" || data.is_empty() {
        return Err(Error::new(
            Code::Format,
            "native host public key is malformed",
        ));
    }
    Ok(format!("{algorithm} {data}"))
}

fn read_key_file(path: &Path, size: usize, private: bool, name: &str) -> Result<Vec<u8>> {
    if !path.is_absolute() {
        return Err(Error::new(
            Code::Format,
            format!("{name} path is not absolute"),
        ));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    if !metadata.file_type().is_file()
        || metadata.file_type().is_symlink()
        || !owned_regular(&metadata)
        || metadata.len() != size as u64
        || (private && !mode_is(&metadata, 0o600))
        || (!private && mode_of(&metadata) & 0o022 != 0)
    {
        return Err(Error::new(
            Code::Format,
            format!("{name} has unsafe type, size, or mode"),
        ));
    }
    let mut bytes = Vec::with_capacity(size);
    file.read_to_end(&mut bytes).context(path.display())?;
    if bytes.len() != size {
        return Err(Error::new(
            Code::Format,
            format!("{name} changed size while it was read"),
        ));
    }
    Ok(bytes)
}

fn derive_public_key(private: &Path) -> Result<String> {
    let mut command = Command::new("/usr/bin/ssh-keygen");
    command
        .args(["-y", "-f"])
        .arg(private)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setpgid is async-signal-safe and touches no Rust state.
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
    let mut child = command.spawn().map_err(|error| {
        Error::new(
            Code::NotFound,
            format!("ssh-keygen is needed to verify the native host key: {error}"),
        )
    })?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .by_ref()
            .take(4097)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr
            .by_ref()
            .take(4097)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + KEYGEN_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) | Err(_) => break None,
        }
    };
    kill_process_group(&mut child);
    let waited = child.wait().ok();
    let stdout = stdout_reader
        .join()
        .map_err(|_| Error::new(Code::Io, "ssh-keygen stdout reader panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| Error::new(Code::Io, "ssh-keygen stderr reader panicked"))??;
    let status = status
        .or(waited)
        .ok_or_else(|| Error::new(Code::Io, "ssh-keygen did not stop within its deadline"))?;
    if !status.success() || stdout.len() > 4096 || stderr.len() > 4096 {
        return Err(Error::new(
            Code::Format,
            format!(
                "ssh-keygen could not verify the native host key: {}",
                String::from_utf8_lossy(&stderr).trim()
            ),
        ));
    }
    String::from_utf8(stdout)
        .map_err(|_| Error::new(Code::Format, "ssh-keygen returned a non-UTF-8 public key"))
}

fn kill_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = child.kill();
}

fn utf8_absolute(path: &Path, name: &str) -> Result<String> {
    if !path.is_absolute() {
        return Err(Error::new(
            Code::Format,
            format!("{name} path is not absolute"),
        ));
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new(Code::Format, format!("{name} path is not UTF-8")))
}

fn read_exact_file(path: &Path, mode: u32, least: u64, most: u64, name: &str) -> Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(name)?;
    let metadata = file.metadata().context(name)?;
    if !metadata.file_type().is_file()
        || metadata.file_type().is_symlink()
        || !owned_regular(&metadata)
        || !mode_is(&metadata, mode)
        || metadata.len() < least
        || metadata.len() > most
    {
        return Err(Error::new(
            Code::Format,
            format!("{name} has unsafe type, size, or mode"),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.by_ref()
        .take(most.saturating_add(1))
        .read_to_end(&mut bytes)
        .context(name)?;
    if (bytes.len() as u64) < least || (bytes.len() as u64) > most {
        return Err(Error::new(
            Code::Format,
            format!("{name} changed size while it was read"),
        ));
    }
    Ok(bytes)
}

fn require_directory(path: &Path, mode: u32, name: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || !owned_by_user(&metadata)
        || !mode_is(&metadata, mode)
    {
        return Err(Error::new(
            Code::Format,
            format!("{name} is not a protected directory"),
        ));
    }
    Ok(())
}

fn parse_mode(mode: &str) -> Result<u32> {
    let parsed = u32::from_str_radix(mode, 8).map_err(|_| {
        Error::new(
            Code::Format,
            "native materialization has an invalid file mode",
        )
    })?;
    if mode.len() != 4 || parsed > 0o777 || parsed & 0o022 != 0 {
        return Err(Error::new(
            Code::Format,
            "native materialization has an unsafe file mode",
        ));
    }
    Ok(parsed)
}

fn plain_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn add_parents(path: &str, result: &mut BTreeSet<String>) {
    let mut parent = path;
    while let Some((before, _)) = parent.rsplit_once('/') {
        result.insert(before.to_owned());
        parent = before;
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn require_unique_occurrence(haystack: &[u8], needle: &[u8], name: &str) -> Result<()> {
    if count_occurrences(haystack, needle) != 1 {
        return Err(Error::new(
            Code::Format,
            format!("materialized ramdisk does not carry exactly one {name}"),
        ));
    }
    Ok(())
}

fn full_sha256(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(unix)]
fn mode_of(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode_of(_metadata: &fs::Metadata) -> u32 {
    0o600
}

fn mode_is(metadata: &fs::Metadata, expected: u32) -> bool {
    #[cfg(unix)]
    {
        mode_of(metadata) == expected
    }
    #[cfg(not(unix))]
    {
        let _ = (metadata, expected);
        true
    }
}

#[cfg(unix)]
fn owned_by_user(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    metadata.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_user(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn owned_regular(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    owned_by_user(metadata) && metadata.nlink() == 1
}

#[cfg(not(unix))]
fn owned_regular(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_boards::release::Receipt;
    use orchard_formats::hfs::{Entry, Kind, Meta};
    use orchard_formats::hfs_write::{self, Options};

    const RUN_ID: &str = "01234567-89ab-cdef-8123-456789abcdef";

    struct Fixture {
        _temporary: tempfile::TempDir,
        provider: Provider,
        request: Request,
        output: PathBuf,
        pins: Vec<Pin>,
        client_offset: u64,
        client_template_sha256: String,
        recovery_marker_offset: u64,
        recovery_marker_before_sha256: String,
        container_bytes: u64,
        hfs_bytes: u64,
    }

    fn set_mode(path: &Path, mode: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = (path, mode);
    }

    fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
        fs::write(path, bytes).unwrap();
        set_mode(path, mode);
    }

    fn member(path: &str, mode: u32, bytes: &[u8]) -> Member {
        Member {
            path: path.into(),
            bytes: bytes.len() as u64,
            mode,
            sha256: sha256(bytes),
        }
    }

    fn provider(root: &Path) -> Provider {
        Provider {
            root: root.into(),
            route: ROUTE.into(),
            platform: "darwin-arm64".into(),
            index: Receipt {
                url: "file:///index.json".into(),
                bytes: 100,
                sha256: "a".repeat(64),
                expanded_bytes: None,
            },
            archive: Receipt {
                url: "file:///provider.tar.gz".into(),
                bytes: 200,
                sha256: "b".repeat(64),
                expanded_bytes: None,
            },
            manifest_sha256: "c".repeat(64),
            source_repository: "example/native-provider".into(),
            source_revision: "d".repeat(40),
            materializer: member("bin/materialize-native", 0o755, b"materializer"),
            launcher: member("bin/launch-native", 0o755, b"launcher"),
            launch: super::super::native_provider::test_launch_contract(),
            recipe: member("recipe/p105-13G36.json", 0o644, b"recipe"),
        }
    }

    fn make_key(directory: &Path, name: &str, comment: &str) -> PathBuf {
        let path = directory.join(name);
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    }

    fn hfs_meta(mode: u16) -> Meta {
        Meta {
            mode,
            owner: 0,
            group: 0,
            created: 1,
            modified: 1,
            ..Meta::default()
        }
    }

    fn folder(path: &str) -> Entry {
        Entry {
            path: path.into(),
            meta: hfs_meta(0o700),
            kind: Kind::Folder,
        }
    }

    fn file(path: &str, mode: u16, bytes: Vec<u8>) -> Entry {
        Entry {
            path: path.into(),
            meta: hfs_meta(mode),
            kind: Kind::File(bytes),
        }
    }

    fn find_once(bytes: &[u8], needle: &[u8]) -> usize {
        let found: Vec<_> = bytes
            .windows(needle.len())
            .enumerate()
            .filter_map(|(at, window)| (window == needle).then_some(at))
            .collect();
        assert_eq!(found.len(), 1);
        found[0]
    }

    fn recovery_marker(host_key_public_sha256: &str) -> Vec<u8> {
        let value = serde_json::json!({
            "schema": 1,
            "model": "iPad2,5",
            "build": "13G36",
            "internal_volumes_expected_unmounted": true,
            "root_device_expected": "/dev/md0",
            "ramdisk_bytes": 33_554_432,
            "host_key_public_sha256": host_key_public_sha256,
        });
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        bytes.resize(2_472, b' ');
        bytes
    }

    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let private = temporary.path().join("private");
        fs::create_dir(&private).unwrap();
        set_mode(&private, 0o700);
        let client_private = make_key(&private, "client_ed25519", "orchard-p105-client-012345");
        let host_private = make_key(&private, "host_ed25519", "orchard-p105-host-012345");
        let keys = transaction_keys(
            RUN_ID,
            &client_private.with_extension("pub"),
            &host_private,
            &host_private.with_extension("pub"),
        )
        .unwrap();

        let client_template: Vec<u8> = (0..108).map(|index| 33 + index as u8 % 80).collect();
        let host_private_template: Vec<u8> =
            (0..419).map(|index| 17 + (index * 7) as u8 % 180).collect();
        let host_public_template: Vec<u8> =
            (0..106).map(|index| 21 + (index * 5) as u8 % 170).collect();
        let base_marker = recovery_marker(&"e".repeat(64));
        let entries = vec![
            folder("/"),
            folder("/private"),
            folder("/private/etc"),
            folder("/private/etc/ssh"),
            folder("/private/var"),
            folder("/private/var/root"),
            folder("/private/var/root/.ssh"),
            file(CLIENT_DESTINATION, 0o600, client_template.clone()),
            file(
                HOST_PRIVATE_DESTINATION,
                0o600,
                host_private_template.clone(),
            ),
            file(HOST_PUBLIC_DESTINATION, 0o644, host_public_template.clone()),
            file(RECOVERY_MARKER_DESTINATION, 0o444, base_marker.clone()),
        ];
        let volume = hfs_write::write(
            &entries,
            &Options {
                name: "Native".into(),
                block_size: 4096,
                created: 1,
                modified: 1,
                finder: [0; 32],
                min_size: 1 << 20,
                slack: 0,
            },
        )
        .unwrap();
        let mut base_ramdisk = vec![0u8; 64];
        base_ramdisk.extend(volume);
        base_ramdisk.extend([0u8; 28]);
        let client_offset = find_once(&base_ramdisk, &client_template);
        let host_private_offset = find_once(&base_ramdisk, &host_private_template);
        let host_public_offset = find_once(&base_ramdisk, &host_public_template);
        let recovery_marker_offset = find_once(&base_ramdisk, &base_marker);
        let mut materialized_marker = base_marker.clone();
        let old = "e".repeat(64);
        let old_offset = find_once(&materialized_marker, old.as_bytes());
        materialized_marker[old_offset..old_offset + 64]
            .copy_from_slice(keys.host_public_sha256.as_bytes());
        let mut ramdisk = base_ramdisk.clone();
        ramdisk[client_offset..client_offset + 108]
            .copy_from_slice(keys.client_public_line.as_bytes());
        ramdisk[host_private_offset..host_private_offset + 419]
            .copy_from_slice(&keys.host_private_bytes);
        ramdisk[host_public_offset..host_public_offset + 106]
            .copy_from_slice(keys.host_public_line.as_bytes());
        ramdisk[recovery_marker_offset..recovery_marker_offset + materialized_marker.len()]
            .copy_from_slice(&materialized_marker);

        let source_data: Vec<(&'static str, Vec<u8>)> = vec![
            ("ios_kloader", b"kloader".to_vec()),
            ("ibss_raw", b"ibss".to_vec()),
            ("ibec_raw", b"ibec".to_vec()),
            ("base_ramdisk", base_ramdisk.clone()),
            ("devicetree_img3", b"devicetree".to_vec()),
            ("kernelcache_img3", b"kernelcache".to_vec()),
            ("recovery_marker", base_marker.clone()),
        ];
        let mut sources = BTreeMap::new();
        let mut pins = Vec::new();
        for (role, bytes) in &source_data {
            let path = private.join(format!("{role}.source"));
            write_mode(&path, bytes, 0o600);
            let digest: &'static str = Box::leak(sha256(bytes).into_boxed_str());
            pins.push(Pin {
                role,
                size: bytes.len() as u64,
                sha256: digest,
            });
            sources.insert(
                (*role).into(),
                SourceReceipt {
                    path,
                    size: bytes.len() as u64,
                    sha256: digest.into(),
                },
            );
        }
        let provider = provider(temporary.path());
        let target = Target {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            capacity_bytes: 64_000_000_000,
            ecid: 0x1f5e41c7da8,
        };
        let request = request_with_pins(&provider, RUN_ID, target, sources, keys, &pins).unwrap();

        let output = temporary.path().join("output");
        fs::create_dir(&output).unwrap();
        set_mode(&output, 0o700);
        for directory in ["etc", "etc/ssh", "inputs"] {
            fs::create_dir(output.join(directory)).unwrap();
            set_mode(&output.join(directory), 0o700);
        }
        let outputs = vec![
            (
                "etc/ssh/ssh_host_ed25519_key.pub",
                0o644,
                request.keys.host_public_line.as_bytes().to_vec(),
            ),
            ("inputs/kloader", 0o755, b"kloader".to_vec()),
            ("inputs/iBSS.raw", 0o644, b"ibss".to_vec()),
            ("inputs/iBEC.raw", 0o644, b"ibec".to_vec()),
            ("inputs/ramdisk.dmg", 0o600, ramdisk.clone()),
            ("inputs/devicetree.img3", 0o644, b"devicetree".to_vec()),
            ("inputs/kernelcache.img3", 0o644, b"kernelcache".to_vec()),
            ("inputs/recovery-marker", 0o644, materialized_marker.clone()),
        ];
        let mut files = Vec::new();
        let mut by_path = BTreeMap::new();
        for (path, mode, bytes) in outputs {
            write_mode(&output.join(path), &bytes, mode);
            let receipt = member(path, mode, &bytes);
            files.push(serde_json::json!({
                "path": path,
                "bytes": bytes.len(),
                "mode": format!("{mode:04o}"),
                "sha256": receipt.sha256,
            }));
            by_path.insert(path.to_owned(), receipt);
        }
        let inputs = Inputs {
            ios_kloader: by_path["inputs/kloader"].clone(),
            ibss_raw: by_path["inputs/iBSS.raw"].clone(),
            ibec_raw: by_path["inputs/iBEC.raw"].clone(),
            ramdisk: by_path["inputs/ramdisk.dmg"].clone(),
            devicetree_img3: by_path["inputs/devicetree.img3"].clone(),
            kernelcache_img3: by_path["inputs/kernelcache.img3"].clone(),
            recovery_marker: by_path["inputs/recovery-marker"].clone(),
        };
        let boot = boot_payload_hash(&provider, &request, &inputs).unwrap();
        let range =
            |role: &str, offset: usize, before: &[u8], after: &[u8], publish_after: bool| {
                serde_json::json!({
                    "role": role,
                    "offset": offset,
                    "bytes": after.len(),
                    "before_sha256": sha256(before),
                    "after_sha256": publish_after.then(|| sha256(after)),
                })
            };
        let source_receipts: BTreeMap<_, _> = request
            .sources
            .iter()
            .map(|(role, receipt)| {
                (
                    role,
                    serde_json::json!({
                        "bytes": receipt.size,
                        "sha256": receipt.sha256,
                    }),
                )
            })
            .collect();
        let manifest = serde_json::json!({
            "kind": OUTPUT_KIND,
            "schema": 1,
            "provider": {
                "repository": provider.source_repository,
                "revision": provider.source_revision,
                "index_sha256": provider.index.sha256,
                "archive_sha256": provider.archive.sha256,
                "manifest_sha256": provider.manifest_sha256,
                "launch_contract_sha256": provider.launch.sha256(),
            },
            "request_sha256": request.sha256,
            "route": {"name": ROUTE, "protocol": 1},
            "target": request.target,
            "keys": {
                "client_public": {
                    "algorithm": "ssh-ed25519",
                    "sha256": request.keys.client_public_sha256,
                    "blob_sha256": request.keys.client_blob_sha256,
                    "comment": "orchard-p105-client-012345",
                    "destination": CLIENT_DESTINATION,
                    "uid": 0,
                    "gid": 0,
                    "mode": "0600",
                    "bytes": 108,
                },
                "host_public": {
                    "algorithm": "ssh-ed25519",
                    "sha256": request.keys.host_public_sha256,
                    "blob_sha256": request.keys.host_public_blob_sha256,
                    "member": "etc/ssh/ssh_host_ed25519_key.pub",
                    "bytes": 106,
                },
                "host_private": {
                    "placement": "ramdisk-only",
                    "path": HOST_PRIVATE_DESTINATION,
                    "bytes": 419,
                    "exported": false,
                },
            },
            "ramdisk": {
                "member": "inputs/ramdisk.dmg",
                "format": "img3-hfs-plus",
                "base_source": "base_ramdisk",
                "hfs_base_offset": 64,
                "hfs_bytes": base_ramdisk.len() - 64 - 28,
                "changed_ranges": [
                    range("client_authorized_key", client_offset, &client_template, request.keys.client_public_line.as_bytes(), true),
                    range("native_host_private_key", host_private_offset, &host_private_template, &request.keys.host_private_bytes, false),
                    range("native_host_public_key", host_public_offset, &host_public_template, request.keys.host_public_line.as_bytes(), true),
                    range("recovery_marker", recovery_marker_offset, &base_marker, &materialized_marker, true),
                ],
            },
            "sources": source_receipts,
            "files": files,
            "boot_payload_sha256": boot,
        });
        write_mode(
            &output.join("MANIFEST.json"),
            &serde_json::to_vec_pretty(&manifest).unwrap(),
            0o600,
        );
        Fixture {
            _temporary: temporary,
            provider,
            request,
            output,
            pins,
            client_offset: client_offset as u64,
            client_template_sha256: sha256(&client_template),
            recovery_marker_offset: recovery_marker_offset as u64,
            recovery_marker_before_sha256: sha256(&base_marker),
            container_bytes: base_ramdisk.len() as u64,
            hfs_bytes: (base_ramdisk.len() - 64 - 28) as u64,
        }
    }

    impl Fixture {
        fn verify(&self) -> Result<Materialization> {
            self.verify_request(&self.request)
        }

        fn verify_request(&self, request: &Request) -> Result<Materialization> {
            verify_with_pins(
                &self.provider,
                request,
                &self.output,
                &self.pins,
                RamdiskContract {
                    container_bytes: self.container_bytes,
                    hfs_offset: 64,
                    hfs_bytes: self.hfs_bytes,
                    trailer_bytes: 28,
                    client_window_offset: self.client_offset,
                    client_template_sha256: &self.client_template_sha256,
                    recovery_marker_offset: self.recovery_marker_offset,
                    recovery_marker_before_sha256: &self.recovery_marker_before_sha256,
                },
                false,
            )
        }
    }

    fn private_sentinel(fixture: &Fixture) -> String {
        let private = std::str::from_utf8(&fixture.request.keys.host_private_bytes).unwrap();
        let fragment: String = private
            .lines()
            .nth(1)
            .unwrap()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(24)
            .collect();
        assert_eq!(fragment.len(), 24);
        format!("private-{fragment}")
    }

    fn assert_private_redacted(error: Error, sentinel: &str) {
        let serialized = serde_json::to_string(&error).unwrap();
        let digest = sha256(sentinel.as_bytes());
        for rendered in [&error.message, &serialized] {
            assert!(!rendered.contains(sentinel));
            assert!(!rendered.contains(&digest));
        }
    }

    fn write_manifest(path: &Path, value: &serde_json::Value) {
        write_mode(path, &serde_json::to_vec_pretty(value).unwrap(), 0o600);
    }

    #[test]
    fn request_binds_sources_target_and_both_public_fingerprints() {
        let fixture = fixture();
        let value: serde_json::Value = serde_json::from_slice(&fixture.request.bytes).unwrap();
        assert_eq!(value["kind"], REQUEST_KIND);
        assert_eq!(value["target"]["ecid"], 0x1f5e41c7da8u64);
        assert_eq!(
            value["provider"]["launch_contract_sha256"],
            fixture.provider.launch.sha256()
        );
        assert_eq!(
            value["keys"]["client_public"]["sha256"],
            fixture.request.keys.client_public_sha256
        );
        assert_eq!(
            value["keys"]["client_public"]["blob_sha256"],
            fixture.request.keys.client_blob_sha256
        );
        assert_eq!(
            value["keys"]["native_host_private"]["public_sha256"],
            fixture.request.keys.host_public_sha256
        );
        assert_eq!(
            value["keys"]["native_host_private"]["public_blob_sha256"],
            fixture.request.keys.host_public_blob_sha256
        );
        assert_eq!(
            public_blob(&fixture.request.keys.client_public_line)
                .unwrap()
                .len(),
            51
        );
        assert_eq!(
            value["client_public_key_path"],
            fixture.request.keys.client_public_path.to_str().unwrap()
        );
        assert_eq!(
            value["native_host_private_key_path"],
            fixture.request.keys.host_private_path.to_str().unwrap()
        );
        assert!(value.to_string().find("client_ed25519\"").is_none());
        assert_eq!(fixture.request.sha256, sha256(&fixture.request.bytes));
        let debug = format!("{:?}", fixture.request);
        assert!(!debug.contains("OPENSSH PRIVATE KEY"));
        assert!(!debug.contains(&format!("{:?}", fixture.request.keys.host_private_bytes)));
    }

    #[test]
    fn verifies_private_output_hfs_keys_and_canonical_boot_receipt() {
        let fixture = fixture();
        let materialized = fixture.verify().unwrap();
        assert_eq!(materialized.inputs.ibec_raw.path, "inputs/iBEC.raw");
        assert_eq!(materialized.inputs.ramdisk.mode, 0o600);
        assert_eq!(
            materialized.client_public_sha256,
            fixture.request.keys.client_public_sha256
        );
        assert_eq!(
            materialized.client_blob_sha256,
            fixture.request.keys.client_blob_sha256
        );
        assert_eq!(
            materialized.host_public_blob_sha256,
            fixture.request.keys.host_public_blob_sha256
        );
        assert!(full_sha256(&materialized.boot_payload_sha256));
        let marker = fs::read(fixture.output.join("inputs/recovery-marker")).unwrap();
        assert_eq!(materialized.inputs.recovery_marker.sha256, sha256(&marker));
        assert_ne!(
            materialized.inputs.recovery_marker.sha256,
            fixture.recovery_marker_before_sha256
        );
        let marker: serde_json::Value = serde_json::from_slice(&marker).unwrap();
        assert_eq!(
            marker["host_key_public_sha256"],
            fixture.request.keys.host_public_sha256
        );
    }

    #[test]
    fn private_output_rejects_public_ramdisk_extra_files_and_tampering() {
        let fixture = fixture();
        set_mode(&fixture.output.join("inputs/ramdisk.dmg"), 0o644);
        assert_eq!(fixture.verify().unwrap_err().code, Code::Format);
        set_mode(&fixture.output.join("inputs/ramdisk.dmg"), 0o600);
        write_mode(&fixture.output.join("extra"), b"x", 0o600);
        assert_eq!(fixture.verify().unwrap_err().code, Code::Format);
        fs::remove_file(fixture.output.join("extra")).unwrap();
        let mut ramdisk = fs::read(fixture.output.join("inputs/ramdisk.dmg")).unwrap();
        ramdisk[fixture.client_offset as usize] ^= 1;
        write_mode(&fixture.output.join("inputs/ramdisk.dmg"), &ramdisk, 0o600);
        assert_eq!(fixture.verify().unwrap_err().code, Code::Format);
    }

    #[test]
    fn provider_controlled_manifest_and_output_names_are_redacted() {
        let fixture = fixture();
        let sentinel = private_sentinel(&fixture);
        let manifest_path = fixture.output.join("MANIFEST.json");
        let original = fs::read(&manifest_path).unwrap();

        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        manifest
            .as_object_mut()
            .unwrap()
            .insert(sentinel.clone(), serde_json::Value::Bool(true));
        write_manifest(&manifest_path, &manifest);
        assert_private_redacted(fixture.verify().unwrap_err(), &sentinel);

        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        manifest["files"][0]["path"] = serde_json::Value::String(sentinel.clone());
        write_manifest(&manifest_path, &manifest);
        assert_private_redacted(fixture.verify().unwrap_err(), &sentinel);

        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        manifest["ramdisk"]["changed_ranges"][0]["role"] =
            serde_json::Value::String(sentinel.clone());
        write_manifest(&manifest_path, &manifest);
        assert_private_redacted(fixture.verify().unwrap_err(), &sentinel);

        write_mode(&manifest_path, &original, 0o600);
        write_mode(&fixture.output.join(&sentinel), b"provider output", 0o600);
        assert_private_redacted(fixture.verify().unwrap_err(), &sentinel);
    }

    #[test]
    fn key_and_request_admission_rejects_wrong_comments_and_changed_sources() {
        let fixture = fixture();
        let mut keys = fixture.request.keys.clone();
        keys.client_public_line = keys
            .client_public_line
            .replace("client-012345", "client-ffffff");
        assert!(validate_retained_keys(RUN_ID, &keys).is_err());

        let source = fixture.request.sources.get("ibec_raw").unwrap();
        write_mode(&source.path, b"changed", 0o600);
        assert!(verify_sources(&fixture.request.sources, &fixture.pins).is_err());
    }

    #[test]
    fn retained_request_fields_and_bytes_are_authenticated_again() {
        let fixture = fixture();
        let mut changed_target = fixture.request.clone();
        changed_target.target.ecid += 1;
        assert_eq!(
            fixture.verify_request(&changed_target).unwrap_err().code,
            Code::Format
        );

        let mut changed_key = fixture.request.clone();
        changed_key.keys.client_public_sha256 = "f".repeat(64);
        assert_eq!(
            fixture.verify_request(&changed_key).unwrap_err().code,
            Code::Format
        );

        let mut changed_bytes = fixture.request.clone();
        changed_bytes.bytes.push(b' ');
        changed_bytes.sha256 = sha256(&changed_bytes.bytes);
        assert_eq!(
            fixture.verify_request(&changed_bytes).unwrap_err().code,
            Code::Format
        );

        let mut changed_launch = fixture.request.clone();
        let mut value: serde_json::Value = serde_json::from_slice(&changed_launch.bytes).unwrap();
        value["provider"]["launch_contract_sha256"] = serde_json::Value::String("f".repeat(64));
        changed_launch.bytes = serde_json::to_vec(&value).unwrap();
        changed_launch.sha256 = sha256(&changed_launch.bytes);
        assert_eq!(
            fixture.verify_request(&changed_launch).unwrap_err().code,
            Code::Format
        );
    }

    #[test]
    fn recovery_marker_and_private_digest_contracts_are_fail_closed() {
        let fixture = fixture();
        let base = fs::read(&fixture.request.sources.get("recovery_marker").unwrap().path).unwrap();
        let updated = fs::read(fixture.output.join("inputs/recovery-marker")).unwrap();
        verify_recovery_marker(&base, &updated, &fixture.request.keys.host_public_sha256).unwrap();
        let mut changed_value: serde_json::Value = serde_json::from_slice(&updated).unwrap();
        changed_value["model"] = serde_json::Value::String("iPad2,4".into());
        let mut changed = serde_json::to_vec_pretty(&changed_value).unwrap();
        changed.push(b'\n');
        changed.resize(updated.len(), b' ');
        assert!(
            verify_recovery_marker(&base, &changed, &fixture.request.keys.host_public_sha256)
                .is_err()
        );

        let manifest_path = fixture.output.join("MANIFEST.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        let private = manifest["ramdisk"]["changed_ranges"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|range| range["role"] == "native_host_private_key")
            .unwrap();
        private["after_sha256"] = serde_json::Value::String("a".repeat(64));
        write_mode(
            &manifest_path,
            &serde_json::to_vec_pretty(&manifest).unwrap(),
            0o600,
        );
        assert_eq!(fixture.verify().unwrap_err().code, Code::Format);
    }

    #[test]
    fn transaction_material_must_occupy_one_container_window() {
        require_unique_occurrence(b"prefix-key-suffix", b"key", "test key").unwrap();
        assert!(require_unique_occurrence(b"key-and-key", b"key", "test key").is_err());
        assert!(require_unique_occurrence(b"no key", b"", "test key").is_err());
    }

    #[test]
    fn qualified_layout_and_journal_boot_digest_vector_are_exact() {
        assert_eq!(
            QUALIFIED_RAMDISK.hfs_offset
                + QUALIFIED_RAMDISK.hfs_bytes
                + QUALIFIED_RAMDISK.trailer_bytes,
            QUALIFIED_RAMDISK.container_bytes
        );
        assert_eq!(QUALIFIED_RAMDISK.recovery_marker_offset, 24_379_456);

        let temporary = tempfile::tempdir().unwrap();
        let provider = provider(temporary.path());
        let client_private = make_key(
            temporary.path(),
            "client_ed25519",
            "orchard-p105-client-012345",
        );
        let host_private = make_key(temporary.path(), "host_ed25519", "orchard-p105-host-012345");
        let mut keys = transaction_keys(
            RUN_ID,
            &client_private.with_extension("pub"),
            &host_private,
            &host_private.with_extension("pub"),
        )
        .unwrap();
        keys.client_public_sha256 = "a".repeat(64);
        keys.host_public_sha256 = "b".repeat(64);
        let request = Request {
            bytes: Vec::new(),
            sha256: String::new(),
            run_id: RUN_ID.into(),
            target: Target {
                board: "p105".into(),
                hardware_model: "p105ap".into(),
                product: "iPad2,5".into(),
                ios_build: "13G36".into(),
                capacity_bytes: 64_000_000_000,
                ecid: 0x1f5e41c7da8,
            },
            sources: BTreeMap::new(),
            keys,
        };
        let receipt = |path: &str, bytes: u64, mode: u32, digest: &str| Member {
            path: path.into(),
            bytes,
            mode,
            sha256: digest.into(),
        };
        let inputs = Inputs {
            ios_kloader: receipt("inputs/kloader", 1024, 0o755, &"a".repeat(64)),
            ibss_raw: receipt("inputs/iBSS.raw", 1024, 0o644, &"b".repeat(64)),
            ibec_raw: receipt(
                "inputs/iBEC.raw",
                282_624,
                0o644,
                "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9",
            ),
            ramdisk: receipt("inputs/ramdisk.dmg", 1024, 0o600, &"d".repeat(64)),
            devicetree_img3: receipt("inputs/devicetree.img3", 1024, 0o644, &"a".repeat(64)),
            kernelcache_img3: receipt("inputs/kernelcache.img3", 1024, 0o644, &"b".repeat(64)),
            recovery_marker: receipt("inputs/recovery-marker", 1024, 0o644, &"c".repeat(64)),
        };
        assert_eq!(
            boot_payload_hash(&provider, &request, &inputs).unwrap(),
            "b3d722d97499d2fa697757186a498a2599ab20a5eaf9cfef48639399bfc7935c"
        );
    }

    #[test]
    fn run_id_and_qualified_ibec_contract_are_fail_closed() {
        assert!(run_suffix("01234567-89AB-cdef-8123-456789abcdef").is_err());
        let fixture = fixture();
        let mut wrong = fixture.pins.clone();
        wrong
            .iter_mut()
            .find(|pin| pin.role == "ibec_raw")
            .unwrap()
            .size = 282_624;
        assert!(verify_fixed_members(
            &Inputs {
                ios_kloader: member("inputs/kloader", 0o755, b"kloader"),
                ibss_raw: member("inputs/iBSS.raw", 0o644, b"ibss"),
                ibec_raw: member("inputs/iBEC.raw", 0o644, b"ibec"),
                ramdisk: member("inputs/ramdisk.dmg", 0o600, b"ramdisk"),
                devicetree_img3: member("inputs/devicetree.img3", 0o644, b"devicetree"),
                kernelcache_img3: member("inputs/kernelcache.img3", 0o644, b"kernelcache"),
                recovery_marker: member("inputs/recovery-marker", 0o644, b"marker"),
            },
            &wrong,
            true,
        )
        .is_err());
    }
}
