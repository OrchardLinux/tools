//! Resolves the separately published P105 native HFS recovery provider.
//!
//! Board data pins a small host index. The selected archive is accepted only
//! when its manifest describes the exact qualified launcher and boot inputs.
use crate::exec::Executor;
use orchard_boards::catalog::{Board, Resize, ResizeDriverIndex};
use orchard_boards::release::Receipt;
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const INDEX_KIND: &str = "resize-hfs.native-provider-index.v1";
const BUNDLE_KIND: &str = "resize-hfs.native-provider-recipe-bundle.v1";
const ROOT: &str = "resize-hfs-native-provider";
const ROUTE: &str = "p105-resize-native";
const COMPLETE: &str = ".complete-1";
const MAX_INDEX: u64 = 1 << 20;
const MAX_ARCHIVE: u64 = 32 << 20;
const MAX_UNPACKED: u64 = 64 << 20;
const MAX_MANIFEST: usize = 1 << 20;
static PARTIAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// One authenticated file from the provider archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub path: String,
    pub bytes: u64,
    pub mode: u32,
    pub sha256: String,
}

/// The authenticated, provider-owned launch contract. Its digest covers the
/// canonical launcher description carried inside the provider manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchContract {
    description: LaunchDescription,
    sha256: String,
}

impl LaunchContract {
    pub fn description(&self) -> &LaunchDescription {
        &self.description
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchDescription {
    pub kind: String,
    pub schema: u32,
    pub route: LaunchRoute,
    pub automatic_retry: bool,
    pub device_dispatcher: String,
    pub materialization_kind: String,
    pub target: LaunchTarget,
    pub input_members: LaunchInputMembers,
    pub entry: LaunchEntry,
    pub recovery: LaunchRecovery,
    pub native_endpoint: NativeEndpoint,
    pub operations: Vec<String>,
    pub success_receipt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRoute {
    pub name: String,
    pub protocol: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchTarget {
    pub board: String,
    pub hardware_model: String,
    pub product: String,
    pub ios_build: String,
    pub capacity_bytes: u64,
    pub ecid_policy: String,
    pub location_policy: String,
    pub chip_id: String,
    pub board_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchInputMembers {
    pub ios_kloader: String,
    pub ibss_raw: String,
    pub ibec_raw: String,
    pub ramdisk: String,
    pub devicetree_img3: String,
    pub kernelcache_img3: String,
    pub recovery_marker: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchEntry {
    pub kloader: LaunchArtifact,
    pub payload: LaunchPayload,
    pub transition_call_budget: u32,
    pub manual_cable_reconnects: u32,
    pub observation_timeout_seconds: u64,
    pub disconnect_outcome: String,
    pub identity: UsbIdentityContract,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchArtifact {
    pub member: String,
    #[serde(rename = "bytes")]
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchPayload {
    pub role: String,
    pub member: String,
    #[serde(rename = "bytes")]
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsbIdentityContract {
    pub mode: String,
    pub product: String,
    pub ecid_policy: String,
    pub location_policy: String,
    pub chip_id: String,
    pub board_id: String,
    pub serial_number_policy: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRecovery {
    pub getenv_timeout_seconds: u64,
    pub command_timeout_seconds: u64,
    pub preflight: LaunchPreflight,
    pub loads: Vec<LaunchLoad>,
    pub console_drain: ConsoleDrain,
    pub final_loadaddr: String,
    pub bootx: BootxContract,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchPreflight {
    pub loadaddr: String,
    pub ramdisk_size: String,
    pub color_command: String,
    pub color_reply: String,
    pub owner_confirmation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchLoad {
    pub role: String,
    pub member: String,
    pub send_timeout_seconds: u64,
    pub filesize: String,
    pub command: Option<String>,
    pub command_reply: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsoleDrain {
    pub interface: u8,
    pub input_alt: u8,
    pub output_alt: u8,
    pub bulk_in_endpoint: u8,
    pub bytes_maximum: u64,
    pub timeout_milliseconds: u64,
    pub required_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootxContract {
    pub command: String,
    pub call_budget: u32,
    pub outcome_rule: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeEndpoint {
    pub transport: String,
    pub udid: String,
    pub product: String,
    pub port: u16,
    pub location_policy: String,
    pub observation_timeout_seconds: u64,
    pub ssh_timeout_seconds: u64,
    pub marker_member: String,
    pub marker_path: String,
    pub mounts_command: String,
    pub proof_clock: String,
    pub bootx_to_keyed_endpoint_seconds_maximum: u64,
    pub mounts: Vec<[String; 3]>,
}

/// A verified public recipe provider extracted into the host cache. It holds
/// no Apple firmware and no private key. A coordinator gives its client
/// public key and native-host private key to the materializer through private
/// run state, then verifies the transaction-private output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    pub root: PathBuf,
    pub route: String,
    pub platform: String,
    pub index: Receipt,
    pub archive: Receipt,
    pub manifest_sha256: String,
    pub source_repository: String,
    pub source_revision: String,
    pub materializer: Member,
    pub launcher: Member,
    pub launch: LaunchContract,
    pub recipe: Member,
}

impl Provider {
    /// The extracted path of a manifest member.
    pub fn path(&self, member: &Member) -> PathBuf {
        self.root.join(&member.path)
    }
}

#[derive(Debug, Clone)]
struct Pin {
    url: String,
    size: u64,
    sha256: String,
}

impl From<&ResizeDriverIndex> for Pin {
    fn from(value: &ResizeDriverIndex) -> Pin {
        Pin {
            url: value.url.clone(),
            size: value.size,
            sha256: value.sha256.clone(),
        }
    }
}

impl Pin {
    fn check(mut self, what: &str, limit: u64) -> Result<Pin> {
        if !(self.url.starts_with("https://") || self.url.starts_with("file:///")) {
            return Err(Error::new(
                Code::Format,
                format!("{what} URL must use HTTPS or an absolute file:// path"),
            ));
        }
        if self.size == 0 || self.size > limit {
            return Err(Error::new(
                Code::TooLarge,
                format!("{what} has an invalid byte count"),
            ));
        }
        if !full_sha256_case_insensitive(&self.sha256) {
            return Err(Error::new(
                Code::Format,
                format!("{what} sha256 is not 64 hex digits"),
            ));
        }
        self.sha256.make_ascii_lowercase();
        Ok(self)
    }

    fn receipt(&self) -> Receipt {
        Receipt {
            url: self.url.clone(),
            bytes: self.size,
            sha256: self.sha256.clone(),
            expanded_bytes: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    kind: String,
    schema: u32,
    providers: BTreeMap<String, IndexPin>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexPin {
    url: String,
    #[serde(rename = "bytes")]
    size: u64,
    sha256: String,
}

impl From<IndexPin> for Pin {
    fn from(value: IndexPin) -> Pin {
        Pin {
            url: value.url,
            size: value.size,
            sha256: value.sha256,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    kind: String,
    schema: u32,
    route: ManifestRoute,
    host: ManifestHost,
    source: ManifestSource,
    target: ManifestTarget,
    materializer: ManifestMaterializer,
    launcher: ManifestLauncher,
    recipe: ManifestRecipe,
    security: ManifestSecurity,
    files: Vec<ManifestFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestRoute {
    name: String,
    protocol: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestMaterializer {
    path: String,
    protocol: u32,
    request_kind: String,
    output_kind: String,
    network: String,
    source_policy: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestLauncher {
    path: String,
    protocol: u32,
    description: LaunchDescription,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestRecipe {
    path: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestSecurity {
    distribution: String,
    client_private_key: String,
    host_private_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestHost {
    platform: String,
    system: String,
    machine: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestSource {
    repository: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestTarget {
    board: String,
    hardware_model: String,
    product: String,
    ios_build: String,
    capacity_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    path: String,
    #[serde(rename = "bytes")]
    size: u64,
    mode: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    kind: String,
    schema: u32,
    target: ManifestTarget,
    sources: RecipeSources,
    keys: RecipeKeys,
    materialization: RecipeMaterialization,
    output: RecipeOutput,
    #[serde(default)]
    support_files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeSources {
    ios_kloader: RecipeSource,
    ibss_raw: RecipeSource,
    ibec_raw: RecipeSource,
    base_ramdisk: RecipeSource,
    devicetree_img3: RecipeSource,
    kernelcache_img3: RecipeSource,
    recovery_marker: RecipeSource,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeSource {
    #[serde(rename = "bytes")]
    size: u64,
    sha256: String,
    provenance_receipt_sha256: String,
    cache: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeKeys {
    client_public: RecipePublicKey,
    native_host: RecipeHostKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipePublicKey {
    algorithm: String,
    #[serde(rename = "bytes")]
    size: u64,
    comment_prefix: String,
    comment_hex_digits: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeHostKey {
    algorithm: String,
    private_format: String,
    private_bytes: u64,
    public_bytes: u64,
    comment_prefix: String,
    comment_hex_digits: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeMaterialization {
    request_kind: String,
    output_kind: String,
    client_public_path_field: String,
    native_host_private_path_field: String,
    network: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeOutput {
    root_mode: String,
    manifest_mode: String,
    ramdisk_mode: String,
    hfs_base_offset: u64,
}

fn qualified_launch_description() -> serde_json::Value {
    serde_json::json!({
        "kind": "resize-hfs.native-launcher-description.v2",
        "schema": 2,
        "route": {"name": "p105-resize-native", "protocol": 1},
        "automatic_retry": false,
        "device_dispatcher": "Orchard Tools coordinator",
        "materialization_kind": "resize-hfs.native-materialization.v1",
        "target": {
            "board": "p105",
            "hardware_model": "p105ap",
            "product": "iPad2,5",
            "ios_build": "13G36",
            "capacity_bytes": 64_000_000_000u64,
            "ecid_policy": "run-target",
            "location_policy": "run-target",
            "chip_id": "8942",
            "board_id": "0a",
        },
        "input_members": {
            "ios_kloader": "inputs/kloader",
            "ibss_raw": "inputs/iBSS.raw",
            "ibec_raw": "inputs/iBEC.raw",
            "ramdisk": "inputs/ramdisk.dmg",
            "devicetree_img3": "inputs/devicetree.img3",
            "kernelcache_img3": "inputs/kernelcache.img3",
            "recovery_marker": "inputs/recovery-marker",
        },
        "entry": {
            "kloader": {
                "member": "inputs/kloader",
                "bytes": 52_064,
                "sha256": "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132",
            },
            "payload": {
                "role": "native-recovery-ibec",
                "member": "inputs/iBEC.raw",
                "bytes": 282_624,
                "sha256": "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9",
            },
            "transition_call_budget": 1,
            "manual_cable_reconnects": 1,
            "observation_timeout_seconds": 30,
            "disconnect_outcome": "submission-unknown-reconnect-then-observe-exact-recovery",
            "identity": {
                "mode": "recovery",
                "product": "Apple Mobile Device (Recovery Mode)",
                "ecid_policy": "run-target",
                "location_policy": "run-target",
                "chip_id": "8942",
                "board_id": "0a",
                "serial_number_policy": "run-target",
            },
        },
        "recovery": {
            "getenv_timeout_seconds": 30,
            "command_timeout_seconds": 30,
            "preflight": {
                "loadaddr": "0x80000000",
                "ramdisk_size": "0x4000000",
                "color_command": "bgcolor 0 0 255",
                "color_reply": "acknowledged",
                "owner_confirmation": "blue-screen-visible",
            },
            "loads": [
                {
                    "role": "ramdisk",
                    "member": "inputs/ramdisk.dmg",
                    "send_timeout_seconds": 180,
                    "filesize": "0x200005c",
                    "command": "ramdisk",
                    "command_reply": "acknowledged",
                },
                {
                    "role": "devicetree",
                    "member": "inputs/devicetree.img3",
                    "send_timeout_seconds": 180,
                    "filesize": "0x13870",
                    "command": "devicetree",
                    "command_reply": "acknowledged",
                },
                {
                    "role": "kernelcache",
                    "member": "inputs/kernelcache.img3",
                    "send_timeout_seconds": 180,
                    "filesize": "0xa3badc",
                    "command": null,
                    "command_reply": null,
                },
            ],
            "console_drain": {
                "interface": 1,
                "input_alt": 1,
                "output_alt": 0,
                "bulk_in_endpoint": 129,
                "bytes_maximum": 4096,
                "timeout_milliseconds": 250,
                "required_bytes": 0,
            },
            "final_loadaddr": "0x80000000",
            "bootx": {
                "command": "bootx",
                "call_budget": 1,
                "outcome_rule": "disconnect-is-unknown-no-replay",
            },
        },
        "native_endpoint": {
            "transport": "usbmux",
            "udid": "9aeaad99a945c43e3cf99559e862b83ddf2e452d",
            "product": "iPad",
            "port": 22,
            "location_policy": "run-target",
            "observation_timeout_seconds": 30,
            "ssh_timeout_seconds": 30,
            "marker_member": "inputs/recovery-marker",
            "marker_path": "/private/etc/p105-recovery-build.json",
            "mounts_command": "/sbin/mount",
            "proof_clock": "host-unix-seconds",
            "bootx_to_keyed_endpoint_seconds_maximum": 300,
            "mounts": [["/dev/md0", "/", "hfs"], ["devfs", "/dev", "devfs"]],
        },
        "operations": [
            "stage-ios",
            "submit-native-recovery-ibec",
            "reconnect-cable",
            "observe-recovery",
            "set-blue",
            "confirm-blue-screen",
            "load-ramdisk",
            "load-devicetree",
            "load-kernelcache",
            "prepare-bootx",
            "bootx",
            "verify-native",
        ],
        "success_receipt": "resize-hfs.native-launch-terminal.v2",
    })
}

fn verify_launch_contract(
    description: &LaunchDescription,
    target: &ManifestTarget,
) -> Result<LaunchContract> {
    let actual = serde_json::to_value(description).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native provider launch description cannot be encoded: {error}"),
        )
    })?;
    if actual != qualified_launch_description()
        || description.target.board != target.board
        || description.target.hardware_model != target.hardware_model
        || description.target.product != target.product
        || description.target.ios_build != target.ios_build
        || description.target.capacity_bytes != target.capacity_bytes
    {
        return Err(Error::new(
            Code::Format,
            "native provider launch contract is unqualified",
        ));
    }
    Ok(LaunchContract {
        description: description.clone(),
        sha256: launch_description_sha256(description)?,
    })
}

pub(super) fn launch_description_sha256(description: &LaunchDescription) -> Result<String> {
    let actual = serde_json::to_value(description).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native provider launch description cannot be encoded: {error}"),
        )
    })?;
    let mut canonical = serde_json::to_vec(&canonical_json(actual)).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native provider launch description cannot be encoded: {error}"),
        )
    })?;
    canonical.push(b'\n');
    Ok(sha256(&canonical))
}

fn canonical_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.into_iter().map(canonical_json).collect())
        }
        serde_json::Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical_json(value));
            }
            serde_json::Value::Object(ordered)
        }
        value => value,
    }
}

#[cfg(test)]
pub(crate) fn test_launch_contract() -> LaunchContract {
    let description = serde_json::from_value(qualified_launch_description()).unwrap();
    verify_launch_contract(
        &description,
        &ManifestTarget {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            capacity_bytes: 64_000_000_000,
        },
    )
    .unwrap()
}

#[cfg(test)]
pub(crate) fn test_launch_contract_for_members(
    kloader: &Member,
    payload: &Member,
) -> LaunchContract {
    let mut description: LaunchDescription =
        serde_json::from_value(qualified_launch_description()).unwrap();
    description.entry.kloader.size = kloader.bytes;
    description.entry.kloader.sha256 = kloader.sha256.clone();
    description.entry.payload.size = payload.bytes;
    description.entry.payload.sha256 = payload.sha256.clone();
    let sha256 = launch_description_sha256(&description).unwrap();
    LaunchContract {
        description,
        sha256,
    }
}

/// Resolves the native provider for `board`. A missing publication pin is a
/// release-state error and occurs before any device operation.
pub fn resolve(board: &Board, executor: &Executor) -> Result<Provider> {
    let policy = super::policy::resolve(board)?;
    resolve_with_policy(board, &policy, executor)
}

pub(crate) fn resolve_with_policy(
    board: &Board,
    policy: &Resize,
    executor: &Executor,
) -> Result<Provider> {
    let route = policy
        .routes
        .as_ref()
        .map(|routes| routes.native.as_str())
        .ok_or_else(|| {
            Error::new(
                Code::NotFound,
                format!("{} has no native resize recovery route", board.name),
            )
        })?;
    if route != ROUTE {
        return Err(Error::new(
            Code::Unsupported,
            format!("{} native resize route is not qualified", board.name),
        ));
    }
    let index = published_index(&board.name, &policy)?;
    resolve_for(
        &board.name,
        &board.products,
        &policy,
        index,
        executor,
        &super::artifact::host_platform()?,
    )
}

fn published_index<'a>(board: &str, policy: &'a Resize) -> Result<&'a ResizeDriverIndex> {
    policy.native_provider_index.as_ref().ok_or_else(|| {
        Error::new(
            Code::NotFound,
            format!("{board} has no published native resize provider index"),
        )
        .hint("use board data that pins a released native provider")
    })
}

fn resolve_for(
    board: &str,
    products: &[String],
    policy: &Resize,
    index_pin: &ResizeDriverIndex,
    executor: &Executor,
    platform: &str,
) -> Result<Provider> {
    let index_pin = Pin::from(index_pin).check("native provider index", MAX_INDEX)?;
    let index_receipt = index_pin.receipt();
    let index_path = executor.download(&index_receipt)?;
    let index_bytes = read_pinned(&index_path, &index_pin)?;
    let mut index: Index = serde_json::from_slice(&index_bytes).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native provider index is not valid JSON: {error}"),
        )
    })?;
    if index.kind != INDEX_KIND || index.schema != 1 || index.providers.is_empty() {
        return Err(Error::new(
            Code::Format,
            "native provider index has another kind, schema, or no providers",
        ));
    }
    for (name, pin) in &index.providers {
        if !valid_platform(name) {
            return Err(Error::new(
                Code::Format,
                format!("native provider index has invalid platform {name}"),
            ));
        }
        Pin {
            url: pin.url.clone(),
            size: pin.size,
            sha256: pin.sha256.clone(),
        }
        .check("native provider archive", MAX_ARCHIVE)?;
    }
    let archive_pin = index.providers.remove(platform).ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!("native provider index has no archive for {platform}"),
        )
    })?;
    let archive_pin = Pin::from(archive_pin).check("native provider archive", MAX_ARCHIVE)?;
    let archive_receipt = archive_pin.receipt();
    let archive_path = executor.download(&archive_receipt)?;
    let packed = read_pinned(&archive_path, &archive_pin)?;
    let tar = gunzip(&packed)?;
    let archive = orchard_formats::tar::read(&tar)?;
    require_canonical_tar(&tar, &archive)?;
    let members = tar_members(&tar)?;
    let manifest_path = format!("{ROOT}/MANIFEST.json");
    let manifest_file = archive
        .files
        .iter()
        .find(|file| file.path == manifest_path)
        .ok_or_else(|| Error::new(Code::Format, "native provider has no MANIFEST.json"))?;
    if manifest_file.data.len() > MAX_MANIFEST {
        return Err(Error::new(
            Code::TooLarge,
            "native provider manifest is too large",
        ));
    }
    let manifest_sha256 = sha256(manifest_file.data);
    let manifest: Manifest = serde_json::from_slice(manifest_file.data).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native provider manifest is not valid JSON: {error}"),
        )
    })?;
    let verified = verify_manifest(
        &manifest, &archive, &members, board, products, policy, platform,
    )?;
    let destination = executor
        .cache()
        .join("external-resize/native-providers")
        .join(&archive_pin.sha256);
    extract(&archive, &destination, &archive_pin.sha256)?;
    Ok(Provider {
        root: destination.join(ROOT),
        route: ROUTE.into(),
        platform: platform.into(),
        index: index_receipt,
        archive: archive_receipt,
        manifest_sha256,
        source_repository: manifest.source.repository,
        source_revision: manifest.source.revision,
        materializer: verified.materializer,
        launcher: verified.launcher,
        launch: verified.launch,
        recipe: verified.recipe,
    })
}

fn require_canonical_tar(tar: &[u8], archive: &orchard_formats::tar::Archive<'_>) -> Result<()> {
    let entries: Vec<_> = archive
        .files
        .iter()
        .map(|file| orchard_formats::tar::Entry {
            path: &file.path,
            mode: file.mode,
            data: file.data,
        })
        .collect();
    let canonical = orchard_formats::tar::write(&entries)?;
    if canonical != tar {
        return Err(Error::new(
            Code::Format,
            "native provider tar is not in canonical recipe-bundle form",
        ));
    }
    Ok(())
}

struct VerifiedMembers {
    materializer: Member,
    launcher: Member,
    launch: LaunchContract,
    recipe: Member,
}

fn verify_manifest(
    manifest: &Manifest,
    archive: &orchard_formats::tar::Archive<'_>,
    members: &[TarMember],
    board: &str,
    products: &[String],
    policy: &Resize,
    platform: &str,
) -> Result<VerifiedMembers> {
    if manifest.kind != BUNDLE_KIND || manifest.schema != 1 {
        return Err(Error::new(
            Code::Format,
            "native provider manifest has another kind or schema",
        ));
    }
    let route = policy.routes.as_ref().map(|routes| routes.native.as_str());
    if route != Some(ROUTE) || manifest.route.name != ROUTE || manifest.route.protocol != 1 {
        return Err(Error::new(
            Code::Format,
            "native provider route differs from board data",
        ));
    }
    if manifest.materializer.path != "bin/materialize-native"
        || manifest.materializer.protocol != 1
        || manifest.materializer.request_kind != "resize-hfs.native-materialize-request.v1"
        || manifest.materializer.output_kind != "resize-hfs.native-materialization.v1"
        || manifest.materializer.network != "forbidden"
        || manifest.materializer.source_policy != "local-cache-only"
        || manifest.launcher.path != "bin/launch-native"
        || manifest.launcher.protocol != 2
        || manifest.recipe.path != "recipe/p105-13G36.json"
        || !full_sha256(&manifest.recipe.sha256)
        || manifest.security.distribution != "recipe-only"
        || manifest.security.client_private_key != "forbidden"
        || manifest.security.host_private_key != "local-material-only"
    {
        return Err(Error::new(
            Code::Format,
            "native provider materializer contract is unqualified",
        ));
    }
    let launch = verify_launch_contract(&manifest.launcher.description, &manifest.target)?;
    let described_platform = canonical_platform(&manifest.host.system, &manifest.host.machine)
        .ok_or_else(|| Error::new(Code::Format, "native provider manifest has an unknown host"))?;
    if manifest.host.platform != described_platform || manifest.host.platform != platform {
        return Err(Error::new(
            Code::Format,
            "native provider archive is for another host",
        ));
    }
    if !valid_repository(&manifest.source.repository) || !full_revision(&manifest.source.revision) {
        return Err(Error::new(
            Code::Format,
            "native provider source is not a repository and full lowercase commit",
        ));
    }
    if manifest.target.board != board
        || manifest.target.board != "p105"
        || manifest.target.hardware_model != "p105ap"
        || manifest.target.product != "iPad2,5"
        || !products.contains(&manifest.target.product)
        || manifest.target.ios_build != "13G36"
        || manifest.target.capacity_bytes != 64_000_000_000
        || !policy.builds.contains(&manifest.target.ios_build)
    {
        return Err(Error::new(
            Code::Format,
            "native provider target is not the qualified P105 13G36 target",
        ));
    }
    if manifest.files.len() < 3 || manifest.files.len() > 64 {
        return Err(Error::new(
            Code::Format,
            "native provider manifest has an invalid file count",
        ));
    }
    let mut archived = BTreeMap::new();
    for file in &archive.files {
        if archived.insert(file.path.as_str(), file).is_some() {
            return Err(Error::new(
                Code::Format,
                format!("native provider archive repeats {}", file.path),
            ));
        }
    }
    let manifest_path = format!("{ROOT}/MANIFEST.json");
    if archived
        .get(manifest_path.as_str())
        .is_none_or(|file| file.mode != 0o644)
    {
        return Err(Error::new(
            Code::Format,
            "native provider MANIFEST.json is missing or has the wrong mode",
        ));
    }
    let mut expected_files = BTreeSet::from([manifest_path]);
    let mut expected_directories = BTreeSet::from([ROOT.to_owned()]);
    let mut inventory = BTreeMap::new();
    for file in &manifest.files {
        if !plain_relative_path(&file.path) || file.path == "MANIFEST.json" {
            return Err(Error::new(
                Code::Format,
                format!("native provider manifest has an unsafe path: {}", file.path),
            ));
        }
        if !full_sha256(&file.sha256) || file.size == 0 || file.size > 16 << 20 {
            return Err(Error::new(
                Code::Format,
                format!(
                    "native provider manifest has invalid metadata for {}",
                    file.path
                ),
            ));
        }
        let mode = parse_mode(&file.mode, &file.path)?;
        let full = format!("{ROOT}/{}", file.path);
        if !expected_files.insert(full.clone()) {
            return Err(Error::new(
                Code::Format,
                format!("native provider manifest repeats {}", file.path),
            ));
        }
        add_parents(&full, &mut expected_directories);
        let archived_file = archived.get(full.as_str()).ok_or_else(|| {
            Error::new(
                Code::Format,
                format!("native provider archive is missing {}", file.path),
            )
        })?;
        if archived_file.data.len() as u64 != file.size
            || archived_file.mode != mode
            || sha256(archived_file.data) != file.sha256
        {
            return Err(Error::new(
                Code::Format,
                format!(
                    "native provider archive does not match its manifest for {}",
                    file.path
                ),
            ));
        }
        reject_public_secret_or_firmware(&file.path, archived_file.data)?;
        inventory.insert(
            file.path.clone(),
            Member {
                path: file.path.clone(),
                bytes: file.size,
                mode,
                sha256: file.sha256.clone(),
            },
        );
    }
    if archived.keys().copied().collect::<BTreeSet<_>>()
        != expected_files.iter().map(String::as_str).collect()
    {
        return Err(Error::new(
            Code::Format,
            "native provider archive has files outside its manifest",
        ));
    }
    for member in members {
        match member.kind {
            TarMemberKind::File if !expected_files.contains(&member.path) => {
                return Err(Error::new(
                    Code::Format,
                    format!("native provider archive has unlisted file {}", member.path),
                ));
            }
            TarMemberKind::Directory
                if !expected_directories.contains(&member.path) || member.mode != 0o755 =>
            {
                return Err(Error::new(
                    Code::Format,
                    format!(
                        "native provider archive has unlisted or unsafe directory {}",
                        member.path
                    ),
                ));
            }
            _ => {}
        }
    }
    let materializer = named_member(
        &manifest.materializer.path,
        None,
        &inventory,
        "bin/materialize-native",
        0o755,
        "materializer",
    )?;
    let launcher = named_member(
        &manifest.launcher.path,
        None,
        &inventory,
        "bin/launch-native",
        0o755,
        "launcher",
    )?;
    let recipe = named_member(
        &manifest.recipe.path,
        Some(&manifest.recipe.sha256),
        &inventory,
        "recipe/p105-13G36.json",
        0o644,
        "recipe",
    )?;
    let recipe_bytes = archived
        .get(format!("{ROOT}/{}", recipe.path).as_str())
        .expect("verified recipe inventory")
        .data;
    let recipe_contract: Recipe = serde_json::from_slice(recipe_bytes).map_err(|error| {
        Error::new(
            Code::Format,
            format!("native provider recipe is not valid JSON: {error}"),
        )
    })?;
    verify_recipe(&recipe_contract, &manifest.target)?;
    let support_files: BTreeSet<_> = recipe_contract.support_files.iter().cloned().collect();
    if support_files
        .iter()
        .any(|path| !plain_relative_path(path) || !path.starts_with("recipe/"))
        || support_files.len() != recipe_contract.support_files.len()
    {
        return Err(Error::new(
            Code::Format,
            "native provider recipe has invalid or duplicate support files",
        ));
    }
    let listed_support: BTreeSet<_> = inventory
        .keys()
        .filter(|path| {
            path.as_str() != "recipe/p105-13G36.json"
                && !matches!(
                    path.as_str(),
                    "bin/materialize-native" | "bin/launch-native"
                )
        })
        .cloned()
        .collect();
    if listed_support != support_files {
        return Err(Error::new(
            Code::Format,
            "native provider recipe support files differ from the manifest",
        ));
    }
    Ok(VerifiedMembers {
        materializer,
        launcher,
        launch,
        recipe,
    })
}

fn verify_recipe(recipe: &Recipe, target: &ManifestTarget) -> Result<()> {
    if recipe.kind != "resize-hfs.native-recipe.v1"
        || recipe.schema != 1
        || recipe.target.board != target.board
        || recipe.target.hardware_model != target.hardware_model
        || recipe.target.product != target.product
        || recipe.target.ios_build != target.ios_build
        || recipe.target.capacity_bytes != target.capacity_bytes
    {
        return Err(Error::new(
            Code::Format,
            "native provider recipe kind, schema, or target is unqualified",
        ));
    }
    let sources = [
        (
            "ios_kloader",
            &recipe.sources.ios_kloader,
            52_064,
            "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132",
        ),
        (
            "ibss_raw",
            &recipe.sources.ibss_raw,
            77_824,
            "e3003f7a7f42443e65aba517518941a13b0bf1a6a9f8a1af3a7570e1d4d03d21",
        ),
        (
            "ibec_raw",
            &recipe.sources.ibec_raw,
            282_624,
            "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9",
        ),
        (
            "base_ramdisk",
            &recipe.sources.base_ramdisk,
            33_554_524,
            "2d9be7ee2010ccb517e9fa1b71060091d7cb7ebfae3ec69b4f2d28bab77f44e9",
        ),
        (
            "devicetree_img3",
            &recipe.sources.devicetree_img3,
            79_984,
            "28a95dec44e4307399b8dcd0064b154ed2a4adc89cea4d4034d830dcb99215f4",
        ),
        (
            "kernelcache_img3",
            &recipe.sources.kernelcache_img3,
            10_730_204,
            "e9dd002ab8b74c97af619e6ceee608649823d9a62579a2ce4b4031abf2d8d6d2",
        ),
        (
            "recovery_marker",
            &recipe.sources.recovery_marker,
            2_472,
            "19c49e2f6ad6d6adac31bfddc360a52522c87db686c1acb97959c706969e26c3",
        ),
    ];
    for (role, source, size, digest) in sources {
        if source.size != size
            || source.sha256 != digest
            || source.cache != "private-content-addressed"
            || !full_sha256(&source.provenance_receipt_sha256)
        {
            return Err(Error::new(
                Code::Format,
                format!("native provider recipe source {role} is unqualified"),
            ));
        }
    }
    let client = &recipe.keys.client_public;
    let host = &recipe.keys.native_host;
    if client.algorithm != "ssh-ed25519"
        || client.size != 108
        || client.comment_prefix != "orchard-p105-client-"
        || client.comment_hex_digits != 6
        || host.algorithm != "ssh-ed25519"
        || host.private_format != "openssh"
        || host.private_bytes != 419
        || host.public_bytes != 106
        || host.comment_prefix != "orchard-p105-host-"
        || host.comment_hex_digits != 6
    {
        return Err(Error::new(
            Code::Format,
            "native provider recipe key contract is unqualified",
        ));
    }
    let materialization = &recipe.materialization;
    let output = &recipe.output;
    if materialization.request_kind != "resize-hfs.native-materialize-request.v1"
        || materialization.output_kind != "resize-hfs.native-materialization.v1"
        || materialization.client_public_path_field != "client_public_key_path"
        || materialization.native_host_private_path_field != "native_host_private_key_path"
        || materialization.network != "forbidden"
        || output.root_mode != "0700"
        || output.manifest_mode != "0600"
        || output.ramdisk_mode != "0600"
        || output.hfs_base_offset != 64
    {
        return Err(Error::new(
            Code::Format,
            "native provider recipe materialization contract is unqualified",
        ));
    }
    Ok(())
}

fn named_member(
    artifact_path: &str,
    artifact_sha256: Option<&String>,
    inventory: &BTreeMap<String, Member>,
    path: &str,
    mode: u32,
    name: &str,
) -> Result<Member> {
    if artifact_path != path || artifact_sha256.is_some_and(|sha256| !full_sha256(sha256)) {
        return Err(Error::new(
            Code::Format,
            format!("native provider {name} metadata is invalid"),
        ));
    }
    let member = inventory.get(path).ok_or_else(|| {
        Error::new(
            Code::Format,
            format!("native provider {name} is absent from the inventory"),
        )
    })?;
    if member.mode != mode || artifact_sha256.is_some_and(|sha256| &member.sha256 != sha256) {
        return Err(Error::new(
            Code::Format,
            format!("native provider {name} differs from its inventory"),
        ));
    }
    Ok(member.clone())
}

fn reject_public_secret_or_firmware(path: &str, bytes: &[u8]) -> Result<()> {
    let lower = path.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let private_name = base == "id_ed25519"
        || base == "id_rsa"
        || base == "id_ecdsa"
        || base.contains("private-key")
        || base.contains("private_key")
        || (base.starts_with("ssh_host_") && !base.ends_with(".pub"));
    let output_artifact = lower.starts_with("inputs/")
        || lower.ends_with(".dmg")
        || lower.ends_with(".img3")
        || lower.ends_with(".raw")
        || base == "kloader";
    let private_bytes = contains(bytes, b"-----BEGIN OPENSSH PRIVATE KEY-----")
        || contains(bytes, b"-----BEGIN PRIVATE KEY-----")
        || contains(bytes, b"-----BEGIN RSA PRIVATE KEY-----")
        || contains(bytes, b"openssh-key-v1\0");
    let digest = sha256(bytes);
    let qualified_apple_digest = matches!(
        digest.as_str(),
        "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132"
            | "e3003f7a7f42443e65aba517518941a13b0bf1a6a9f8a1af3a7570e1d4d03d21"
            | "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"
            | "2d9be7ee2010ccb517e9fa1b71060091d7cb7ebfae3ec69b4f2d28bab77f44e9"
            | "28a95dec44e4307399b8dcd0064b154ed2a4adc89cea4d4034d830dcb99215f4"
            | "e9dd002ab8b74c97af619e6ceee608649823d9a62579a2ce4b4031abf2d8d6d2"
            | "19c49e2f6ad6d6adac31bfddc360a52522c87db686c1acb97959c706969e26c3"
    );
    let required_binary = matches!(path, "bin/materialize-native" | "bin/launch-native")
        && bytes.starts_with(b"#!")
        && std::str::from_utf8(bytes).is_ok()
        && bytes.len() <= 2 << 20;
    let recipe_support =
        path.starts_with("recipe/") && std::str::from_utf8(bytes).is_ok() && bytes.len() <= 2 << 20;
    if private_name
        || output_artifact
        || private_bytes
        || qualified_apple_digest
        || !(required_binary || recipe_support)
    {
        return Err(Error::new(
            Code::Format,
            format!("public native provider carries prohibited material at {path}"),
        ));
    }
    Ok(())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn read_pinned(file: &Path, pin: &Pin) -> Result<Vec<u8>> {
    let bytes = fs::read(file).context(file.display())?;
    if bytes.len() as u64 != pin.size || sha256(&bytes) != pin.sha256 {
        return Err(Error::new(
            Code::Format,
            "pinned native provider bytes do not match their receipt",
        )
        .context(file.display()));
    }
    Ok(bytes)
}

fn gunzip(packed: &[u8]) -> Result<Vec<u8>> {
    if packed.len() < 18
        || packed[..3] != [0x1f, 0x8b, 8]
        || packed[3] != 0
        || packed[4..8] != [0, 0, 0, 0]
    {
        return Err(Error::new(
            Code::Format,
            "native provider gzip header is not canonical",
        ));
    }
    let mut unpacked = Vec::new();
    let mut decoder = flate2::bufread::GzDecoder::new(packed);
    decoder
        .by_ref()
        .take(MAX_UNPACKED + 1)
        .read_to_end(&mut unpacked)?;
    if !decoder.into_inner().is_empty() {
        return Err(Error::new(
            Code::Format,
            "native provider gzip has trailing bytes or another member",
        ));
    }
    if unpacked.len() as u64 > MAX_UNPACKED {
        return Err(Error::new(
            Code::TooLarge,
            "native provider archive expands past its limit",
        ));
    }
    Ok(unpacked)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TarMemberKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TarMember {
    path: String,
    kind: TarMemberKind,
    mode: u32,
}

/// Reads ustar metadata that the regular-file reader omits. Links, devices,
/// duplicate names and unexpected paths remain fatal.
fn tar_members(tar: &[u8]) -> Result<Vec<TarMember>> {
    const BLOCK: usize = 512;
    let mut members = Vec::new();
    let mut names = BTreeSet::new();
    let mut at = 0usize;
    while at.checked_add(BLOCK).is_some_and(|end| end <= tar.len()) {
        let header = &tar[at..at + BLOCK];
        if header.iter().all(|byte| *byte == 0) {
            if tar.len() - at < BLOCK * 2 || tar[at..].iter().any(|byte| *byte != 0) {
                return Err(Error::new(
                    Code::Format,
                    "native provider tar has a bad end marker",
                ));
            }
            return Ok(members);
        }
        let size = tar_octal(&header[124..136])?;
        let mode = u32::try_from(tar_octal(&header[100..108])?)
            .map_err(|_| Error::new(Code::Format, "native provider tar has an invalid mode"))?
            & 0o7777;
        let name = tar_text(&header[0..100])?;
        let prefix = tar_text(&header[345..500])?;
        let mut path = if !prefix.is_empty() && &header[257..262] == b"ustar" {
            format!("{prefix}/{name}")
        } else {
            name
        };
        let kind = match header[156] {
            0 | b'0' => TarMemberKind::File,
            b'5' if size == 0 => {
                path = path.strip_suffix('/').unwrap_or(&path).to_owned();
                TarMemberKind::Directory
            }
            _ => {
                return Err(Error::new(
                    Code::Format,
                    format!("native provider tar has a non-file entry at {path}"),
                ));
            }
        };
        if !plain_archive_path(&path) || path.split('/').next() != Some(ROOT) {
            return Err(Error::new(
                Code::Format,
                format!("native provider tar has an unsafe path: {path}"),
            ));
        }
        if !names.insert(path.clone()) {
            return Err(Error::new(
                Code::Format,
                format!("native provider tar repeats {path}"),
            ));
        }
        members.push(TarMember { path, kind, mode });
        let data = usize::try_from(size)
            .map_err(|_| Error::new(Code::TooLarge, "native provider member is too large"))?;
        at = at
            .checked_add(BLOCK)
            .and_then(|start| start.checked_add(data.div_ceil(BLOCK) * BLOCK))
            .ok_or_else(|| Error::new(Code::TooLarge, "native provider tar is too large"))?;
        if at > tar.len() {
            return Err(Error::new(Code::Format, "native provider tar is truncated"));
        }
    }
    Err(Error::new(
        Code::Format,
        "native provider tar has no end marker",
    ))
}

fn tar_octal(field: &[u8]) -> Result<u64> {
    let text = tar_text(field)?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| {
        Error::new(
            Code::Format,
            "native provider tar has invalid octal metadata",
        )
    })
}

fn tar_text(field: &[u8]) -> Result<String> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec())
        .map_err(|_| Error::new(Code::Format, "native provider tar metadata is not UTF-8"))
}

fn valid_platform(platform: &str) -> bool {
    matches!(
        platform,
        "darwin-arm64" | "darwin-x86_64" | "linux-arm64" | "linux-x86_64"
    )
}

fn canonical_platform(system: &str, machine: &str) -> Option<String> {
    let system = match system {
        "macos" | "darwin" => "darwin",
        "linux" => "linux",
        _ => return None,
    };
    let machine = match machine {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "amd64" => "x86_64",
        _ => return None,
    };
    Some(format!("{system}-{machine}"))
}

fn valid_repository(repository: &str) -> bool {
    repository
        .split_once('/')
        .is_some_and(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
}

fn full_revision(revision: &str) -> bool {
    revision.len() == 40
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn full_sha256(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn full_sha256_case_insensitive(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn plain_archive_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 100
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn plain_relative_path(path: &str) -> bool {
    plain_archive_path(path) && !path.starts_with('/')
}

fn parse_mode(mode: &str, path: &str) -> Result<u32> {
    let parsed = u32::from_str_radix(mode, 8).map_err(|_| {
        Error::new(
            Code::Format,
            format!("native provider has an invalid mode for {path}"),
        )
    })?;
    if mode.len() != 4 || parsed > 0o777 || parsed & 0o022 != 0 {
        return Err(Error::new(
            Code::Format,
            format!("native provider has an unsafe mode for {path}"),
        ));
    }
    Ok(parsed)
}

fn add_parents(path: &str, result: &mut BTreeSet<String>) {
    let mut parent = path;
    while let Some((before, _)) = parent.rsplit_once('/') {
        result.insert(before.to_owned());
        parent = before;
    }
}

fn extract(
    archive: &orchard_formats::tar::Archive<'_>,
    destination: &Path,
    archive_sha256: &str,
) -> Result<()> {
    if complete(archive, destination, archive_sha256) {
        return Ok(());
    }
    let parent = destination
        .parent()
        .ok_or_else(|| Error::new(Code::Format, "native provider cache has no parent"))?;
    fs::create_dir_all(parent).context(parent.display())?;
    sync_dir(parent)?;
    if destination.exists() {
        remove_narrow(destination)?;
        sync_dir(parent)?;
    }
    let partial = partial_path(destination, archive_sha256);
    if partial.exists() {
        remove_narrow(&partial)?;
        sync_dir(parent)?;
    }
    fs::create_dir(&partial).context(partial.display())?;
    set_mode(&partial, 0o755)?;
    sync_dir(&partial)?;
    sync_dir(parent)?;
    let result = (|| {
        let (_, directories) = expected_inventory(archive);
        let mut directories: Vec<_> = directories.into_iter().collect();
        directories.sort_by_key(|path| (path.matches('/').count(), path.clone()));
        for directory in &directories {
            let path = partial.join(directory);
            fs::create_dir(&path).context(path.display())?;
            set_mode(&path, 0o755)?;
            sync_dir(&path)?;
        }
        for file in &archive.files {
            let target = partial.join(&file.path);
            let parent = target
                .parent()
                .ok_or_else(|| Error::new(Code::Format, "native provider file has no parent"))?;
            if !parent.is_dir() {
                return Err(Error::new(
                    Code::Format,
                    "native provider file has no extracted parent",
                ));
            }
            let mut output = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&target)
                .context(target.display())?;
            output.write_all(file.data).context(target.display())?;
            output.sync_all().context(target.display())?;
            set_mode(&target, file.mode)?;
            output.sync_all().context(target.display())?;
        }
        directories
            .sort_by_key(|path| (std::cmp::Reverse(path.matches('/').count()), path.clone()));
        for directory in &directories {
            sync_dir(&partial.join(directory))?;
        }
        let marker = partial.join(COMPLETE);
        let mut output = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&marker)
            .context(marker.display())?;
        output
            .write_all(archive_sha256.as_bytes())
            .context(marker.display())?;
        set_mode(&marker, 0o644)?;
        output.sync_all().context(marker.display())?;
        sync_dir(&partial)?;
        if destination.exists() {
            if complete(archive, destination, archive_sha256) {
                remove_narrow(&partial)?;
                sync_dir(parent)?;
                return Ok(());
            }
            remove_narrow(destination)?;
            sync_dir(parent)?;
        }
        fs::rename(&partial, destination).context(destination.display())?;
        sync_dir(parent)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&partial);
        let _ = sync_dir(parent);
        return Err(error);
    }
    if !complete(archive, destination, archive_sha256) {
        remove_narrow(destination)?;
        sync_dir(parent)?;
        return Err(Error::new(
            Code::Format,
            "extracted native provider is incomplete",
        ));
    }
    Ok(())
}

fn partial_path(destination: &Path, archive_sha256: &str) -> PathBuf {
    destination.parent().unwrap_or(destination).join(format!(
        ".{}.{}.partial",
        archive_sha256,
        (u64::from(std::process::id()) << 32) | PARTIAL_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn expected_inventory<'a>(
    archive: &'a orchard_formats::tar::Archive<'a>,
) -> (
    BTreeMap<String, &'a orchard_formats::tar::File<'a>>,
    BTreeSet<String>,
) {
    let mut files = BTreeMap::new();
    let mut directories = BTreeSet::new();
    for file in &archive.files {
        files.insert(file.path.clone(), file);
        add_parents(&file.path, &mut directories);
    }
    (files, directories)
}

fn complete(
    archive: &orchard_formats::tar::Archive<'_>,
    destination: &Path,
    archive_sha256: &str,
) -> bool {
    let metadata = match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {
            metadata
        }
        _ => return false,
    };
    if !mode_is(&metadata, 0o755) {
        return false;
    }
    let (expected_files, expected_directories) = expected_inventory(archive);
    let mut found_files = BTreeSet::new();
    let mut found_directories = BTreeSet::new();
    let mut marker = false;
    let mut pending = vec![(destination.to_owned(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => return false,
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => return false,
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            let relative = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = match fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(_) => return false,
            };
            let kind = metadata.file_type();
            if kind.is_symlink() {
                return false;
            }
            if kind.is_dir() {
                if !expected_directories.contains(&relative)
                    || !found_directories.insert(relative.clone())
                    || !mode_is(&metadata, 0o755)
                {
                    return false;
                }
                pending.push((entry.path(), relative));
                continue;
            }
            if !kind.is_file() {
                return false;
            }
            if relative == COMPLETE {
                if marker
                    || !mode_is(&metadata, 0o644)
                    || fs::read(entry.path()).ok().as_deref() != Some(archive_sha256.as_bytes())
                {
                    return false;
                }
                marker = true;
                continue;
            }
            let Some(expected) = expected_files.get(&relative) else {
                return false;
            };
            if !found_files.insert(relative)
                || metadata.len() != expected.data.len() as u64
                || !mode_is(&metadata, expected.mode)
                || fs::read(entry.path())
                    .ok()
                    .is_none_or(|bytes| sha256(&bytes) != sha256(expected.data))
            {
                return false;
            }
        }
    }
    marker
        && found_files == expected_files.keys().cloned().collect()
        && found_directories == expected_directories
}

#[cfg(unix)]
fn mode_is(metadata: &fs::Metadata, expected: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777 == expected
}

#[cfg(not(unix))]
fn mode_is(_metadata: &fs::Metadata, _expected: u32) -> bool {
    true
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).context(path.display())?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|file| file.sync_all())
        .context(path.display())?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn remove_narrow(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path).context(path.display())
    } else {
        fs::remove_file(path).context(path.display())
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_boards::catalog::{ResizeDriverIndex, ResizeRoutes};
    use orchard_formats::tar::Entry;

    #[derive(Clone)]
    struct OwnedFile {
        path: String,
        mode: u32,
        data: Vec<u8>,
    }

    struct Fixture {
        _temporary: tempfile::TempDir,
        executor: Executor,
        policy: Resize,
        platform: String,
        archive_sha256: String,
        archive_bytes: usize,
    }

    impl Fixture {
        fn resolve(&self) -> Result<Provider> {
            resolve_for(
                "p105",
                &["iPad2,5".into()],
                &self.policy,
                self.policy.native_provider_index.as_ref().unwrap(),
                &self.executor,
                &self.platform,
            )
        }
    }

    fn no_files(_: &mut Vec<OwnedFile>) {}
    fn no_json(_: &mut serde_json::Value) {}
    fn no_tar(_: &mut Vec<u8>) {}

    fn fix_header_checksum(tar: &mut [u8], at: usize) {
        tar[at + 148..at + 156].fill(b' ');
        let sum: u32 = tar[at..at + 512].iter().map(|byte| u32::from(*byte)).sum();
        tar[at + 148..at + 155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    }

    fn recipe_bytes() -> Vec<u8> {
        let source = |bytes: u64, sha256: &str| {
            serde_json::json!({
                "bytes": bytes,
                "sha256": sha256,
                "provenance_receipt_sha256": "b".repeat(64),
                "cache": "private-content-addressed",
            })
        };
        serde_json::to_vec_pretty(&serde_json::json!({
            "kind": "resize-hfs.native-recipe.v1",
            "schema": 1,
            "target": {
                "board": "p105",
                "hardware_model": "p105ap",
                "product": "iPad2,5",
                "ios_build": "13G36",
                "capacity_bytes": 64_000_000_000u64,
            },
            "sources": {
                "ios_kloader": source(52_064, "bec212b4d99a1e3b9fa4add663fa884a2435045d1e47051415f4e26e197f8132"),
                "ibss_raw": source(77_824, "e3003f7a7f42443e65aba517518941a13b0bf1a6a9f8a1af3a7570e1d4d03d21"),
                "ibec_raw": source(282_624, "9f55da1ab7203fe1199593465a5795b5f7a8cdf7d197117b5009239a489fc8a9"),
                "base_ramdisk": source(33_554_524, "2d9be7ee2010ccb517e9fa1b71060091d7cb7ebfae3ec69b4f2d28bab77f44e9"),
                "devicetree_img3": source(79_984, "28a95dec44e4307399b8dcd0064b154ed2a4adc89cea4d4034d830dcb99215f4"),
                "kernelcache_img3": source(10_730_204, "e9dd002ab8b74c97af619e6ceee608649823d9a62579a2ce4b4031abf2d8d6d2"),
                "recovery_marker": source(2_472, "19c49e2f6ad6d6adac31bfddc360a52522c87db686c1acb97959c706969e26c3"),
            },
            "keys": {
                "client_public": {
                    "algorithm": "ssh-ed25519",
                    "bytes": 108,
                    "comment_prefix": "orchard-p105-client-",
                    "comment_hex_digits": 6,
                },
                "native_host": {
                    "algorithm": "ssh-ed25519",
                    "private_format": "openssh",
                    "private_bytes": 419,
                    "public_bytes": 106,
                    "comment_prefix": "orchard-p105-host-",
                    "comment_hex_digits": 6,
                },
            },
            "materialization": {
                "request_kind": "resize-hfs.native-materialize-request.v1",
                "output_kind": "resize-hfs.native-materialization.v1",
                "client_public_path_field": "client_public_key_path",
                "native_host_private_path_field": "native_host_private_key_path",
                "network": "forbidden",
            },
            "output": {
                "root_mode": "0700",
                "manifest_mode": "0600",
                "ramdisk_mode": "0600",
                "hfs_base_offset": 64,
            },
            "support_files": [],
        }))
        .unwrap()
    }

    fn fixture(
        edit_files: impl FnOnce(&mut Vec<OwnedFile>),
        edit_manifest: impl FnOnce(&mut serde_json::Value),
        edit_tar: impl FnOnce(&mut Vec<u8>),
        edit_index: impl FnOnce(&mut serde_json::Value),
    ) -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let platform = super::super::artifact::host_platform().unwrap();
        let (system, machine) = platform.split_once('-').unwrap();
        let mut files = vec![
            OwnedFile {
                path: "bin/materialize-native".into(),
                mode: 0o755,
                data: b"#!/bin/sh\nexit 2\n".to_vec(),
            },
            OwnedFile {
                path: "bin/launch-native".into(),
                mode: 0o755,
                data: b"#!/bin/sh\nexit 2\n".to_vec(),
            },
            OwnedFile {
                path: "recipe/p105-13G36.json".into(),
                mode: 0o644,
                data: recipe_bytes(),
            },
        ];
        edit_files(&mut files);
        let recipe_sha256 = sha256(
            &files
                .iter()
                .find(|file| file.path == "recipe/p105-13G36.json")
                .unwrap()
                .data,
        );
        let inventory: Vec<_> = files
            .iter()
            .map(|file| {
                serde_json::json!({
                    "path": file.path,
                    "bytes": file.data.len(),
                    "mode": format!("{:04o}", file.mode),
                    "sha256": sha256(&file.data),
                })
            })
            .collect();
        let mut manifest = serde_json::json!({
            "kind": BUNDLE_KIND,
            "schema": 1,
            "route": {"name": ROUTE, "protocol": 1},
            "host": {"platform": platform, "system": system, "machine": machine},
            "source": {"repository": "example/native-provider", "revision": "a".repeat(40)},
            "target": {
                "board": "p105",
                "hardware_model": "p105ap",
                "product": "iPad2,5",
                "ios_build": "13G36",
                "capacity_bytes": 64_000_000_000u64,
            },
            "materializer": {
                "path": "bin/materialize-native",
                "protocol": 1,
                "request_kind": "resize-hfs.native-materialize-request.v1",
                "output_kind": "resize-hfs.native-materialization.v1",
                "network": "forbidden",
                "source_policy": "local-cache-only",
            },
            "launcher": {
                "path": "bin/launch-native",
                "protocol": 2,
                "description": qualified_launch_description(),
            },
            "recipe": {"path": "recipe/p105-13G36.json", "sha256": recipe_sha256},
            "security": {
                "distribution": "recipe-only",
                "client_private_key": "forbidden",
                "host_private_key": "local-material-only",
            },
            "files": inventory,
        });
        edit_manifest(&mut manifest);
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
        files.push(OwnedFile {
            path: "MANIFEST.json".into(),
            mode: 0o644,
            data: manifest,
        });
        let names: Vec<String> = files
            .iter()
            .map(|file| format!("{ROOT}/{}", file.path))
            .collect();
        let entries: Vec<_> = files
            .iter()
            .zip(&names)
            .map(|(file, path)| Entry {
                path,
                mode: file.mode,
                data: file.data.as_slice(),
            })
            .collect();
        let mut tar = orchard_formats::tar::write(&entries).unwrap();
        edit_tar(&mut tar);
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(&tar).unwrap();
        let archive = encoder.finish().unwrap();
        let archive_sha256 = sha256(&archive);
        let archive_path = temporary.path().join("native-provider.tar.gz");
        fs::write(&archive_path, &archive).unwrap();
        let mut index = serde_json::json!({
            "kind": INDEX_KIND,
            "schema": 1,
            "providers": {
                platform.clone(): {
                    "url": format!("file://{}", archive_path.display()),
                    "bytes": archive.len(),
                    "sha256": archive_sha256,
                }
            }
        });
        edit_index(&mut index);
        let index = serde_json::to_vec_pretty(&index).unwrap();
        let index_path = temporary.path().join("index.json");
        fs::write(&index_path, &index).unwrap();
        let policy = Resize {
            filesystem: "hfs".into(),
            tool: "resize-hfs".into(),
            ticket_kind: "resize-hfs.recovery.v1".into(),
            builds: vec!["13G36".into()],
            protocol: 1,
            routes: Some(ResizeRoutes {
                native: ROUTE.into(),
                linux: "p105-resize-linux".into(),
            }),
            driver_index: None,
            native_provider_index: Some(ResizeDriverIndex {
                url: format!("file://{}", index_path.display()),
                size: index.len() as u64,
                sha256: sha256(&index),
            }),
        };
        let (events, _received) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &temporary.path().join("cache"), events);
        Fixture {
            _temporary: temporary,
            executor,
            policy,
            platform,
            archive_sha256,
            archive_bytes: archive.len(),
        }
    }

    #[test]
    fn resolves_a_file_indexed_recipe_without_apple_or_private_material() {
        let fixture = fixture(no_files, no_json, no_tar, no_json);
        let provider = fixture.resolve().unwrap();
        assert_eq!(provider.route, ROUTE);
        assert_eq!(provider.archive.sha256, fixture.archive_sha256);
        assert!(provider.index.url.starts_with("file:///"));
        assert!(provider.index.bytes > 0);
        assert_eq!(provider.source_repository, "example/native-provider");
        assert_eq!(provider.materializer.path, "bin/materialize-native");
        assert_eq!(provider.launcher.path, "bin/launch-native");
        assert_eq!(
            provider.launch.description.native_endpoint.udid,
            "9aeaad99a945c43e3cf99559e862b83ddf2e452d"
        );
        assert_eq!(
            provider.launch.sha256,
            "630e4be5c3722d66564a724e88bf4a90c9794cb1f3d012baad54156e126756f8"
        );
        assert_eq!(provider.recipe.path, "recipe/p105-13G36.json");
        assert!(provider.path(&provider.materializer).is_file());
    }

    #[test]
    fn no_publication_pin_stays_unavailable() {
        let mut fixture = fixture(no_files, no_json, no_tar, no_json);
        fixture.policy.native_provider_index = None;
        let error = published_index("p105", &fixture.policy).unwrap_err();
        assert_eq!(error.code, Code::NotFound);
        assert!(error
            .message
            .contains("no published native resize provider"));
    }

    #[test]
    fn https_and_absolute_file_pins_are_supported() {
        for url in [
            "https://example.test/p105-native.json",
            "file:///private/tmp/p105-native.json",
        ] {
            assert!(Pin {
                url: url.into(),
                size: 1,
                sha256: "A".repeat(64),
            }
            .check("test pin", 2)
            .is_ok());
        }
        assert!(Pin {
            url: "file://relative".into(),
            size: 1,
            sha256: "a".repeat(64),
        }
        .check("test pin", 2)
        .is_err());
    }

    #[test]
    fn target_source_route_and_materializer_contracts_are_exact() {
        let edits: [fn(&mut serde_json::Value); 10] = [
            |value| value["target"]["ios_build"] = "13G35".into(),
            |value| value["source"]["revision"] = "A".repeat(40).into(),
            |value| value["route"]["name"] = "other".into(),
            |value| value["materializer"]["network"] = "allowed".into(),
            |value| value["security"]["client_private_key"] = "included".into(),
            |value| {
                value["launcher"]["description"]["native_endpoint"]["udid"] =
                    "swapped-endpoint".into()
            },
            |value| {
                value["launcher"]["description"]["recovery"]["loads"][1]["member"] =
                    "inputs/kernelcache.img3".into()
            },
            |value| value["launcher"]["description"]["recovery"]["bootx"]["command"] = "go".into(),
            |value| value["launcher"]["description"]["operations"][0] = "skip-entry".into(),
            |value| {
                value["launcher"]["description"]["native_endpoint"]["mounts"][0][0] =
                    "/dev/disk0s1".into()
            },
        ];
        for edit in edits {
            let error = fixture(no_files, edit, no_tar, no_json)
                .resolve()
                .unwrap_err();
            assert_eq!(error.code, Code::Format);
        }
    }

    #[test]
    fn recomputed_launch_digests_cannot_admit_provider_drift() {
        let target = ManifestTarget {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            capacity_bytes: 64_000_000_000,
        };
        let edits: [fn(&mut LaunchDescription); 4] = [
            |description| description.recovery.bootx.command = "go".into(),
            |description| description.native_endpoint.udid = "swapped-endpoint".into(),
            |description| description.operations[0] = "skip-entry".into(),
            |description| description.native_endpoint.mounts[0][0] = "/dev/disk0s1".into(),
        ];
        for edit in edits {
            let mut description: LaunchDescription =
                serde_json::from_value(qualified_launch_description()).unwrap();
            let qualified_digest = launch_description_sha256(&description).unwrap();
            edit(&mut description);
            let recomputed_digest = launch_description_sha256(&description).unwrap();
            assert_ne!(recomputed_digest, qualified_digest);
            assert_eq!(
                verify_launch_contract(&description, &target)
                    .unwrap_err()
                    .code,
                Code::Format
            );
        }
    }

    #[test]
    fn public_archive_refuses_private_keys_and_apple_outputs() {
        let private = fixture(
            |files| {
                files.push(OwnedFile {
                    path: "recipe/id_ed25519".into(),
                    mode: 0o600,
                    data: b"-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n".to_vec(),
                });
            },
            no_json,
            no_tar,
            no_json,
        );
        assert_eq!(private.resolve().unwrap_err().code, Code::Format);

        let firmware = fixture(
            |files| {
                files.push(OwnedFile {
                    path: "inputs/iBEC.raw".into(),
                    mode: 0o644,
                    data: b"apple firmware".to_vec(),
                });
            },
            no_json,
            no_tar,
            no_json,
        );
        assert_eq!(firmware.resolve().unwrap_err().code, Code::Format);

        let opaque = fixture(
            |files| {
                files
                    .iter_mut()
                    .find(|file| file.path == "bin/launch-native")
                    .unwrap()
                    .data = vec![0, 0xff, 0x12];
            },
            no_json,
            no_tar,
            no_json,
        );
        assert_eq!(opaque.resolve().unwrap_err().code, Code::Format);
    }

    #[test]
    fn recipe_sources_and_key_inputs_are_frozen() {
        let edits: [fn(&mut serde_json::Value); 4] = [
            |value| value["sources"]["ibec_raw"]["bytes"] = 282_623.into(),
            |value| value["sources"]["base_ramdisk"]["sha256"] = "c".repeat(64).into(),
            |value| value["keys"]["client_public"]["bytes"] = 107.into(),
            |value| value["materialization"]["native_host_private_path_field"] = "key".into(),
        ];
        for edit in edits {
            let fixture = fixture(
                |files| {
                    let recipe = files
                        .iter_mut()
                        .find(|file| file.path == "recipe/p105-13G36.json")
                        .unwrap();
                    let mut value: serde_json::Value =
                        serde_json::from_slice(&recipe.data).unwrap();
                    edit(&mut value);
                    recipe.data = serde_json::to_vec_pretty(&value).unwrap();
                },
                no_json,
                no_tar,
                no_json,
            );
            assert_eq!(fixture.resolve().unwrap_err().code, Code::Format);
        }
    }

    #[test]
    fn pinned_bytes_are_rehashed_immediately_before_use() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("same-size");
        fs::write(&path, b"changed").unwrap();
        let pin = Pin {
            url: format!("file://{}", path.display()),
            size: 7,
            sha256: sha256(b"original"),
        };
        assert_eq!(read_pinned(&path, &pin).unwrap_err().code, Code::Format);

        let fixture = fixture(no_files, no_json, no_tar, |index| {
            let providers = index["providers"].as_object_mut().unwrap();
            let (_, pin) = providers.iter_mut().next().unwrap();
            pin["url"] = "https://example.test/native-provider.tar.gz".into();
        });
        let cache = fixture.executor.cache().join("files");
        fs::create_dir_all(&cache).unwrap();
        fs::write(
            cache.join(&fixture.archive_sha256),
            vec![0; fixture.archive_bytes],
        )
        .unwrap();
        assert_eq!(fixture.resolve().unwrap_err().code, Code::Format);
    }

    #[test]
    fn gzip_members_and_trailing_bytes_are_rejected() {
        let encode = |bytes: &[u8]| {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        };
        let one = encode(b"first");
        assert_eq!(gunzip(&one).unwrap(), b"first");
        let mut joined = one.clone();
        joined.extend(encode(b"second"));
        assert_eq!(gunzip(&joined).unwrap_err().code, Code::Format);
        let mut trailing = one;
        trailing.extend(b"private trailing bytes");
        assert_eq!(gunzip(&trailing).unwrap_err().code, Code::Format);
    }

    #[test]
    fn links_and_unsafe_paths_are_rejected() {
        let link = fixture(
            no_files,
            no_json,
            |tar| {
                tar[156] = b'2';
                fix_header_checksum(tar, 0);
            },
            no_json,
        );
        assert_eq!(link.resolve().unwrap_err().code, Code::Format);

        let traversal = fixture(
            |files| {
                files.push(OwnedFile {
                    path: "recipe/../escape".into(),
                    mode: 0o644,
                    data: b"escape".to_vec(),
                });
            },
            no_json,
            no_tar,
            no_json,
        );
        assert_eq!(traversal.resolve().unwrap_err().code, Code::Format);
    }

    #[test]
    fn tar_padding_and_ignored_header_fields_must_be_canonical() {
        let padding = fixture(
            no_files,
            no_json,
            |tar| {
                let size = tar_octal(&tar[124..136]).unwrap() as usize;
                tar[512 + size] = b'K';
            },
            no_json,
        );
        assert_eq!(padding.resolve().unwrap_err().code, Code::Format);

        let metadata = fixture(
            no_files,
            no_json,
            |tar| {
                tar[136..147].copy_from_slice(b"00000000001");
                fix_header_checksum(tar, 0);
            },
            no_json,
        );
        assert_eq!(metadata.resolve().unwrap_err().code, Code::Format);
    }

    #[test]
    fn damaged_cache_is_replaced_from_the_verified_archive() {
        let fixture = fixture(no_files, no_json, no_tar, no_json);
        let provider = fixture.resolve().unwrap();
        fs::write(provider.root.join("extra"), b"tamper").unwrap();
        let provider = fixture.resolve().unwrap();
        assert!(!provider.root.join("extra").exists());
        assert!(provider.path(&provider.launcher).is_file());
    }

    #[test]
    fn index_and_archive_inventory_are_strict() {
        let bad_kind = fixture(no_files, no_json, no_tar, |value| {
            value["kind"] = "other".into();
        });
        assert_eq!(bad_kind.resolve().unwrap_err().code, Code::Format);

        let unknown = fixture(
            no_files,
            |value| value["unknown"] = true.into(),
            no_tar,
            no_json,
        );
        assert_eq!(unknown.resolve().unwrap_err().code, Code::Format);

        let wrong_mode = fixture(
            |files| {
                files
                    .iter_mut()
                    .find(|file| file.path == "bin/launch-native")
                    .unwrap()
                    .mode = 0o644;
            },
            no_json,
            no_tar,
            no_json,
        );
        assert_eq!(wrong_mode.resolve().unwrap_err().code, Code::Format);
    }

    /// Cross-repository release acceptance with the exact native provider:
    /// ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX=/abs/index.json
    /// ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX_SHA256=<64 hex>
    /// ORCHARD_RESIZE_NATIVE_PROVIDER_ARCHIVE=/abs/provider.tar.gz
    /// ORCHARD_RESIZE_NATIVE_PROVIDER_SHA256=<64 hex> cargo test -p orchard-runtime
    /// released_native_provider -- --ignored --nocapture
    #[test]
    #[ignore = "needs an exact native provider index and archive receipts"]
    fn released_native_provider_matches_the_resolver_contract() {
        let index_path = fs::canonicalize(
            std::env::var_os("ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX")
                .expect("ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX"),
        )
        .unwrap();
        let index = fs::read(&index_path).unwrap();
        let expected_index = std::env::var("ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX_SHA256")
            .expect("ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX_SHA256");
        assert_eq!(sha256(&index), expected_index);

        let archive_path = fs::canonicalize(
            std::env::var_os("ORCHARD_RESIZE_NATIVE_PROVIDER_ARCHIVE")
                .expect("ORCHARD_RESIZE_NATIVE_PROVIDER_ARCHIVE"),
        )
        .unwrap();
        let archive = fs::read(&archive_path).unwrap();
        let expected_archive = std::env::var("ORCHARD_RESIZE_NATIVE_PROVIDER_SHA256")
            .expect("ORCHARD_RESIZE_NATIVE_PROVIDER_SHA256");
        assert_eq!(sha256(&archive), expected_archive);

        let policy = Resize {
            filesystem: "hfs".into(),
            tool: "resize-hfs".into(),
            ticket_kind: "resize-hfs.recovery.v1".into(),
            builds: vec!["13G36".into()],
            protocol: 1,
            routes: Some(ResizeRoutes {
                native: ROUTE.into(),
                linux: "p105-resize-linux".into(),
            }),
            driver_index: None,
            native_provider_index: Some(ResizeDriverIndex {
                url: format!("file://{}", index_path.display()),
                size: index.len() as u64,
                sha256: expected_index,
            }),
        };
        let temporary = tempfile::tempdir().unwrap();
        let (events, _received) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &temporary.path().join("cache"), events);
        let platform = super::super::artifact::host_platform().unwrap();
        let provider = resolve_for(
            "p105",
            &["iPad2,5".into()],
            &policy,
            policy.native_provider_index.as_ref().unwrap(),
            &executor,
            &platform,
        )
        .unwrap();
        assert_eq!(provider.index.sha256, sha256(&index));
        assert_eq!(provider.archive.sha256, expected_archive);
        assert_eq!(provider.route, ROUTE);
        assert_eq!(provider.platform, platform);
        assert!(provider.path(&provider.materializer).is_file());
        assert!(provider.path(&provider.launcher).is_file());
        assert!(provider.path(&provider.recipe).is_file());
        println!(
            "index={} archive={} manifest={} source={} materializer={} launcher={} recipe={}",
            provider.index.sha256,
            provider.archive.sha256,
            provider.manifest_sha256,
            provider.source_revision,
            provider.materializer.sha256,
            provider.launcher.sha256,
            provider.recipe.sha256,
        );
    }
}
