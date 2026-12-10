//! Resolves a board-pinned Resize HFS driver index, verifies the archive it
//! selects for this host, and extracts its exact manifest into the cache.
use crate::exec::Executor;
use orchard_boards::catalog::{Board, Resize, ResizeDriverIndex};
use orchard_boards::release::Receipt;
use orchard_cache::{Code, Context, Error, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const INDEX_KIND: &str = "resize-hfs.orchard-driver-index.v1";
const BUNDLE_KIND: &str = "resize-hfs.orchard-driver-bundle.v1";
const ROOT: &str = "resize-hfs-driver";
const COMPLETE: &str = ".complete-1";
const MAX_INDEX: u64 = 1 << 20;
const MAX_ARCHIVE: u64 = 512 << 20;
const MAX_UNPACKED: u64 = 768 << 20;
const MAX_MANIFEST: usize = 2 << 20;
const MAX_FILES: usize = 512;

/// An authenticated, host-compatible external resize driver in the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Driver {
    pub root: PathBuf,
    pub entrypoint: PathBuf,
    pub platform: String,
    pub protocol: u32,
    pub index_sha256: String,
    pub archive_sha256: String,
    pub manifest_sha256: String,
    pub source_repository: String,
    pub source_revision: String,
    pub target: Target,
}

/// The device qualification recorded by a driver bundle.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub board: String,
    pub hardware_model: String,
    pub product: String,
    pub ios_build: String,
    pub capacity_bytes: u64,
    pub data_target_bytes: u64,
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
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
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
    drivers: BTreeMap<String, IndexPin>,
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
    driver: ManifestDriver,
    host: ManifestHost,
    source: ManifestSource,
    attestation: serde_json::Value,
    target: Target,
    requirements: serde_json::Value,
    artifacts: serde_json::Value,
    files: Vec<ManifestFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestDriver {
    entrypoint: String,
    protocol: u32,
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
struct ManifestFile {
    path: String,
    #[serde(rename = "bytes")]
    size: u64,
    mode: String,
    sha256: String,
}

/// Resolves the external driver for `board`. A board without a published
/// driver index fails before any device operation can begin.
pub fn resolve(board: &Board, executor: &Executor) -> Result<Driver> {
    let policy = board.resize.as_ref().ok_or_else(|| {
        Error::new(
            Code::NotFound,
            format!("{} has no external resize policy", board.name),
        )
    })?;
    let index = policy.driver_index.as_ref().ok_or_else(|| {
        Error::new(
            Code::NotFound,
            format!("{} has no published resize driver index", board.name),
        )
        .hint("use board data that pins a released resize driver")
    })?;
    resolve_for(
        &board.name,
        &board.products,
        policy,
        index,
        executor,
        &host_platform()?,
    )
}

/// The release index's canonical name for this host.
pub fn host_platform() -> Result<String> {
    canonical_platform(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!(
                "external resize drivers do not support {} {} hosts",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        )
    })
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

fn resolve_for(
    board: &str,
    products: &[String],
    policy: &Resize,
    index_pin: &ResizeDriverIndex,
    executor: &Executor,
    platform: &str,
) -> Result<Driver> {
    let index_pin = Pin::from(index_pin).check("resize driver index", MAX_INDEX)?;
    let index_path = executor.download(&index_pin.receipt())?;
    let index_bytes = read_exact(&index_path, index_pin.size)?;
    let mut index: Index = serde_json::from_slice(&index_bytes).map_err(|e| {
        Error::new(
            Code::Format,
            format!("resize driver index is not valid JSON: {e}"),
        )
    })?;
    if index.kind != INDEX_KIND || index.schema != 1 {
        return Err(Error::new(
            Code::Format,
            "resize driver index has another kind or schema",
        ));
    }
    if index.drivers.is_empty() {
        return Err(Error::new(
            Code::Format,
            "resize driver index has no host archives",
        ));
    }
    for (name, pin) in &index.drivers {
        if canonical_platform(
            name.split_once('-').map_or("", |p| p.0),
            name.split_once('-').map_or("", |p| p.1),
        )
        .as_deref()
            != Some(name)
        {
            return Err(Error::new(
                Code::Format,
                format!("resize driver index has invalid platform {name}"),
            ));
        }
        Pin {
            url: pin.url.clone(),
            size: pin.size,
            sha256: pin.sha256.clone(),
        }
        .check("resize driver archive", MAX_ARCHIVE)?;
    }
    let archive_pin = index.drivers.remove(platform).ok_or_else(|| {
        Error::new(
            Code::Unsupported,
            format!("resize driver index has no archive for {platform}"),
        )
    })?;
    let archive_pin = Pin::from(archive_pin).check("resize driver archive", MAX_ARCHIVE)?;
    let archive_path = executor.download(&archive_pin.receipt())?;
    let packed = read_exact(&archive_path, archive_pin.size)?;
    let tar = gunzip(&packed)?;
    let archive = orchard_formats::tar::read(&tar)?;
    let members = tar_members(&tar)?;
    let manifest_file = archive
        .files
        .iter()
        .find(|file| file.path == format!("{ROOT}/MANIFEST.json"))
        .ok_or_else(|| Error::new(Code::Format, "resize driver archive has no MANIFEST.json"))?;
    if manifest_file.data.len() > MAX_MANIFEST {
        return Err(Error::new(
            Code::TooLarge,
            "resize driver manifest is too large",
        ));
    }
    let manifest_sha256 = sha256(manifest_file.data);
    let manifest: Manifest = serde_json::from_slice(manifest_file.data).map_err(|e| {
        Error::new(
            Code::Format,
            format!("resize driver manifest is not valid JSON: {e}"),
        )
    })?;
    verify_manifest(
        &manifest, &archive, &members, board, products, policy, platform,
    )?;
    let destination = executor
        .cache()
        .join("external-resize/drivers")
        .join(&archive_pin.sha256);
    let entrypoint = Path::new(ROOT).join(&manifest.driver.entrypoint);
    extract(&archive, &destination, &archive_pin.sha256, &entrypoint)?;
    Ok(Driver {
        root: destination.join(ROOT),
        entrypoint: destination.join(entrypoint),
        platform: platform.to_owned(),
        protocol: manifest.driver.protocol,
        index_sha256: index_pin.sha256,
        archive_sha256: archive_pin.sha256,
        manifest_sha256,
        source_repository: manifest.source.repository,
        source_revision: manifest.source.revision,
        target: manifest.target,
    })
}

fn read_exact(file: &Path, expected: u64) -> Result<Vec<u8>> {
    let bytes = fs::read(file).context(file.display())?;
    if bytes.len() as u64 != expected {
        return Err(
            Error::new(Code::Format, "pinned artifact changed while it was read")
                .context(file.display()),
        );
    }
    Ok(bytes)
}

fn gunzip(packed: &[u8]) -> Result<Vec<u8>> {
    let mut unpacked = Vec::new();
    flate2::read::GzDecoder::new(packed)
        .take(MAX_UNPACKED + 1)
        .read_to_end(&mut unpacked)?;
    if unpacked.len() as u64 > MAX_UNPACKED {
        return Err(Error::new(
            Code::TooLarge,
            "resize driver archive expands past its limit",
        ));
    }
    Ok(unpacked)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Member {
    path: String,
    kind: MemberKind,
    mode: u32,
}

/// Reads enough ustar metadata to reject links, devices, duplicate names and
/// paths the regular-file reader intentionally ignores.
fn tar_members(tar: &[u8]) -> Result<Vec<Member>> {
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
                    "resize driver tar has a bad end marker",
                ));
            }
            return Ok(members);
        }
        let size = tar_octal(&header[124..136])?;
        let mode = u32::try_from(tar_octal(&header[100..108])?)
            .map_err(|_| Error::new(Code::Format, "resize driver tar has an invalid mode"))?
            & 0o7777;
        let name = tar_text(&header[0..100])?;
        let prefix = tar_text(&header[345..500])?;
        let mut path = if !prefix.is_empty() && &header[257..262] == b"ustar" {
            format!("{prefix}/{name}")
        } else {
            name
        };
        let kind = match header[156] {
            0 | b'0' => MemberKind::File,
            b'5' if size == 0 => {
                path = path.strip_suffix('/').unwrap_or(&path).to_owned();
                MemberKind::Directory
            }
            _ => {
                return Err(Error::new(
                    Code::Format,
                    format!("resize driver tar has a non-file entry at {path}"),
                ))
            }
        };
        if !plain_path(&path) || path.split('/').next() != Some(ROOT) {
            return Err(Error::new(
                Code::Format,
                format!("resize driver tar has an unsafe path: {path}"),
            ));
        }
        if !names.insert(path.clone()) {
            return Err(Error::new(
                Code::Format,
                format!("resize driver tar repeats {path}"),
            ));
        }
        members.push(Member { path, kind, mode });
        let data = usize::try_from(size)
            .map_err(|_| Error::new(Code::TooLarge, "resize driver tar member is too large"))?;
        at = at
            .checked_add(BLOCK)
            .and_then(|start| start.checked_add(data.div_ceil(BLOCK) * BLOCK))
            .ok_or_else(|| Error::new(Code::TooLarge, "resize driver tar is too large"))?;
        if at > tar.len() {
            return Err(Error::new(Code::Format, "resize driver tar is truncated"));
        }
    }
    Err(Error::new(
        Code::Format,
        "resize driver tar has no end marker",
    ))
}

fn tar_octal(field: &[u8]) -> Result<u64> {
    let text = tar_text(field)?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8)
        .map_err(|_| Error::new(Code::Format, "resize driver tar has invalid octal metadata"))
}

fn tar_text(field: &[u8]) -> Result<String> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec())
        .map_err(|_| Error::new(Code::Format, "resize driver tar metadata is not UTF-8"))
}

fn plain_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn verify_manifest(
    manifest: &Manifest,
    archive: &orchard_formats::tar::Archive<'_>,
    members: &[Member],
    board: &str,
    products: &[String],
    policy: &Resize,
    platform: &str,
) -> Result<()> {
    if manifest.kind != BUNDLE_KIND || manifest.schema != 1 {
        return Err(Error::new(
            Code::Format,
            "resize driver manifest has another kind or schema",
        ));
    }
    if manifest.driver.protocol != policy.protocol {
        return Err(Error::new(
            Code::Format,
            "resize driver protocol differs from board data",
        ));
    }
    if !plain_path(&manifest.driver.entrypoint)
        || manifest.driver.entrypoint != format!("driver/{}", policy.tool)
    {
        return Err(Error::new(
            Code::Format,
            "resize driver entrypoint differs from board data",
        ));
    }
    let described_platform = canonical_platform(&manifest.host.system, &manifest.host.machine)
        .ok_or_else(|| Error::new(Code::Format, "resize driver manifest has an unknown host"))?;
    if manifest.host.platform != described_platform || manifest.host.platform != platform {
        return Err(Error::new(
            Code::Format,
            "resize driver archive is for another host",
        ));
    }
    let repository = manifest.source.repository.split_once('/');
    if repository
        .is_none_or(|(owner, name)| owner.is_empty() || name.is_empty() || name.contains('/'))
    {
        return Err(Error::new(
            Code::Format,
            "resize driver source repository is invalid",
        ));
    }
    if manifest.source.revision.len() != 40
        || !manifest
            .source
            .revision
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::new(
            Code::Format,
            "resize driver source revision is not a full lowercase commit",
        ));
    }
    if manifest.target.board != board
        || !products.contains(&manifest.target.product)
        || !policy.builds.contains(&manifest.target.ios_build)
    {
        return Err(Error::new(
            Code::Format,
            "resize driver target differs from board data",
        ));
    }
    if manifest.target.hardware_model.is_empty()
        || manifest.target.capacity_bytes == 0
        || manifest.target.data_target_bytes == 0
        || manifest.target.data_target_bytes >= manifest.target.capacity_bytes
    {
        return Err(Error::new(
            Code::Format,
            "resize driver target geometry is invalid",
        ));
    }
    if !manifest.attestation.is_object()
        || !manifest.requirements.is_object()
        || !manifest.artifacts.is_object()
    {
        return Err(Error::new(
            Code::Format,
            "resize driver manifest metadata is not an object",
        ));
    }
    if manifest.files.is_empty() || manifest.files.len() > MAX_FILES {
        return Err(Error::new(
            Code::Format,
            "resize driver manifest has an invalid file count",
        ));
    }

    let mut archived = BTreeMap::new();
    for file in &archive.files {
        if archived.insert(file.path.as_str(), file).is_some() {
            return Err(Error::new(
                Code::Format,
                format!("resize driver archive repeats {}", file.path),
            ));
        }
    }
    let manifest_path = format!("{ROOT}/MANIFEST.json");
    let manifest_member = archived
        .get(manifest_path.as_str())
        .ok_or_else(|| Error::new(Code::Format, "resize driver archive has no MANIFEST.json"))?;
    if manifest_member.mode != 0o644 {
        return Err(Error::new(
            Code::Format,
            "resize driver MANIFEST.json has the wrong mode",
        ));
    }

    let mut expected_files = BTreeSet::from([manifest_path.clone()]);
    let mut expected_directories = BTreeSet::from([ROOT.to_owned()]);
    let mut entrypoint_mode = None;
    for file in &manifest.files {
        if !plain_path(&file.path)
            || file.path == "MANIFEST.json"
            || file.path.starts_with(&format!("{ROOT}/"))
        {
            return Err(Error::new(
                Code::Format,
                format!("resize driver manifest has an unsafe path: {}", file.path),
            ));
        }
        if file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(Error::new(
                Code::Format,
                format!(
                    "resize driver manifest has an invalid hash for {}",
                    file.path
                ),
            ));
        }
        let mode = u32::from_str_radix(&file.mode, 8).map_err(|_| {
            Error::new(
                Code::Format,
                format!(
                    "resize driver manifest has an invalid mode for {}",
                    file.path
                ),
            )
        })?;
        if file.mode.len() != 4 || mode > 0o777 || mode & 0o022 != 0 {
            return Err(Error::new(
                Code::Format,
                format!(
                    "resize driver manifest has an unsafe mode for {}",
                    file.path
                ),
            ));
        }
        let full = format!("{ROOT}/{}", file.path);
        if !expected_files.insert(full.clone()) {
            return Err(Error::new(
                Code::Format,
                format!("resize driver manifest repeats {}", file.path),
            ));
        }
        add_parents(&full, &mut expected_directories);
        let member = archived.get(full.as_str()).ok_or_else(|| {
            Error::new(
                Code::Format,
                format!("resize driver archive is missing {}", file.path),
            )
        })?;
        if member.data.len() as u64 != file.size
            || member.mode != mode
            || sha256(member.data) != file.sha256
        {
            return Err(Error::new(
                Code::Format,
                format!(
                    "resize driver archive does not match its manifest for {}",
                    file.path
                ),
            ));
        }
        if file.path == manifest.driver.entrypoint {
            entrypoint_mode = Some(mode);
        }
    }
    if archived.keys().copied().collect::<BTreeSet<_>>()
        != expected_files.iter().map(String::as_str).collect()
    {
        return Err(Error::new(
            Code::Format,
            "resize driver archive has files outside its manifest",
        ));
    }
    if entrypoint_mode.is_none_or(|mode| mode & 0o111 == 0) {
        return Err(Error::new(
            Code::Format,
            "resize driver entrypoint is missing or not executable",
        ));
    }
    for member in members {
        match member.kind {
            MemberKind::File if !expected_files.contains(&member.path) => {
                return Err(Error::new(
                    Code::Format,
                    format!("resize driver archive has unlisted file {}", member.path),
                ));
            }
            MemberKind::Directory
                if !expected_directories.contains(&member.path) || member.mode != 0o755 =>
            {
                return Err(Error::new(
                    Code::Format,
                    format!(
                        "resize driver archive has unlisted or unsafe directory {}",
                        member.path
                    ),
                ));
            }
            _ => {}
        }
    }
    Ok(())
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
    entrypoint: &Path,
) -> Result<()> {
    if complete(destination, archive_sha256, entrypoint) {
        return Ok(());
    }
    fs::create_dir_all(destination.parent().unwrap()).context(destination.display())?;
    if destination.exists() {
        remove_narrow(destination)?;
    }
    let partial = destination.parent().unwrap().join(format!(
        ".{}.{}.partial",
        archive_sha256,
        std::process::id()
    ));
    if partial.exists() {
        remove_narrow(&partial)?;
    }
    fs::create_dir(&partial).context(partial.display())?;
    let result = (|| {
        for file in &archive.files {
            let target = partial.join(&file.path);
            let parent = target
                .parent()
                .ok_or_else(|| Error::new(Code::Format, "resize driver file has no parent"))?;
            fs::create_dir_all(parent).context(parent.display())?;
            let mut output = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&target)
                .context(target.display())?;
            output.write_all(file.data).context(target.display())?;
            output.sync_all().context(target.display())?;
            set_mode(&target, file.mode)?;
        }
        let marker = partial.join(COMPLETE);
        fs::write(&marker, archive_sha256).context(marker.display())?;
        fs::File::open(&marker)?.sync_all()?;
        fs::rename(&partial, destination).context(destination.display())?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&partial);
        return Err(error);
    }
    if !complete(destination, archive_sha256, entrypoint) {
        return Err(Error::new(
            Code::Format,
            "extracted resize driver is incomplete",
        ));
    }
    Ok(())
}

fn complete(destination: &Path, archive_sha256: &str, entrypoint: &Path) -> bool {
    let real_dir = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.file_type().is_dir() && !meta.file_type().is_symlink())
    };
    let real_file = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.file_type().is_file() && !meta.file_type().is_symlink())
    };
    real_dir(destination)
        && real_dir(&destination.join(ROOT))
        && real_file(&destination.join(entrypoint))
        && fs::read_to_string(destination.join(COMPLETE)).is_ok_and(|value| value == archive_sha256)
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

fn remove_narrow(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path).context(path.display())
    } else {
        fs::remove_file(path).context(path.display())
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::tar::Entry;

    struct Fixture {
        _temporary: tempfile::TempDir,
        executor: Executor,
        policy: Resize,
        platform: String,
        archive_sha256: String,
    }

    impl Fixture {
        fn resolve(&self) -> Result<Driver> {
            resolve_for(
                "p105",
                &["iPad2,5".to_owned()],
                &self.policy,
                self.policy.driver_index.as_ref().unwrap(),
                &self.executor,
                &self.platform,
            )
        }
    }

    fn fixture(
        edit_manifest: impl FnOnce(&mut serde_json::Value),
        edit_index: impl FnOnce(&mut serde_json::Value),
        extra: &[(&str, &[u8], u32)],
    ) -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let platform = host_platform().unwrap();
        let (system, machine) = platform.split_once('-').unwrap();
        let files = [
            ("driver/resize-hfs", b"#!/bin/sh\n".as_slice(), 0o755),
            ("host/orchard_driver.py", b"# driver\n".as_slice(), 0o644),
        ];
        let listed: Vec<_> = files
            .iter()
            .map(|(path, data, mode)| {
                serde_json::json!({
                    "path": path,
                    "bytes": data.len(),
                    "mode": format!("{mode:04o}"),
                    "sha256": sha256(data),
                })
            })
            .collect();
        let mut manifest = serde_json::json!({
            "kind": BUNDLE_KIND,
            "schema": 1,
            "driver": {"entrypoint": "driver/resize-hfs", "protocol": 1},
            "host": {"platform": platform, "system": system, "machine": machine},
            "source": {"repository": "shaynelegault/resize-hfs", "revision": "a".repeat(40)},
            "attestation": {"external": "<archive>.attestation.json"},
            "target": {
                "board": "p105", "hardware_model": "p105ap", "product": "iPad2,5",
                "ios_build": "13G36", "capacity_bytes": 64_000_000_000u64,
                "data_target_bytes": 40u64 << 30,
            },
            "requirements": {},
            "artifacts": {},
            "files": listed,
        });
        edit_manifest(&mut manifest);
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
        let paths: Vec<_> = files
            .iter()
            .map(|(path, _, _)| format!("{ROOT}/{path}"))
            .collect();
        let mut entries = vec![Entry {
            path: "resize-hfs-driver/MANIFEST.json",
            mode: 0o644,
            data: &manifest,
        }];
        entries.extend(
            files
                .iter()
                .zip(&paths)
                .map(|((_, data, mode), path)| Entry {
                    path,
                    mode: *mode,
                    data,
                }),
        );
        entries.extend(extra.iter().map(|(path, data, mode)| Entry {
            path,
            data,
            mode: *mode,
        }));
        let tar = orchard_formats::tar::write(&entries).unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(&tar).unwrap();
        let archive = encoder.finish().unwrap();
        let archive_sha256 = sha256(&archive);
        let archive_path = temporary.path().join("driver.tar.gz");
        fs::write(&archive_path, &archive).unwrap();
        let mut index = serde_json::json!({
            "kind": INDEX_KIND,
            "schema": 1,
            "drivers": {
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
            routes: None,
            driver_index: Some(ResizeDriverIndex {
                url: format!("file://{}", index_path.display()),
                size: index.len() as u64,
                sha256: sha256(&index),
            }),
        };
        let (events, _received) = std::sync::mpsc::channel();
        let executor = Executor::new(None, &temporary.path().join("cache"), events);
        Fixture {
            executor,
            _temporary: temporary,
            policy,
            platform,
            archive_sha256,
        }
    }

    #[test]
    fn a_local_pinned_index_selects_and_extracts_this_hosts_driver() {
        let fixture = fixture(|_| {}, |_| {}, &[]);
        let driver = fixture.resolve().unwrap();
        assert_eq!(driver.platform, fixture.platform);
        assert_eq!(driver.protocol, 1);
        assert_eq!(driver.archive_sha256, fixture.archive_sha256);
        assert_eq!(driver.source_repository, "shaynelegault/resize-hfs");
        assert_eq!(driver.source_revision, "a".repeat(40));
        assert_eq!(driver.target.product, "iPad2,5");
        assert_eq!(fs::read(&driver.entrypoint).unwrap(), b"#!/bin/sh\n");
        assert_eq!(fixture.resolve().unwrap().entrypoint, driver.entrypoint);
    }

    #[test]
    fn the_outer_index_receipt_and_host_selection_are_mandatory() {
        let mut bad_receipt = fixture(|_| {}, |_| {}, &[]);
        bad_receipt.policy.driver_index.as_mut().unwrap().sha256 = "0".repeat(64);
        assert_eq!(bad_receipt.resolve().unwrap_err().code, Code::Format);

        let wrong_host = fixture(
            |_| {},
            |index| {
                let drivers = index["drivers"].as_object_mut().unwrap();
                let key = drivers.keys().next().unwrap().clone();
                let pin = drivers.remove(&key).unwrap();
                let other = if key == "darwin-arm64" {
                    "linux-x86_64"
                } else {
                    "darwin-arm64"
                };
                drivers.insert(other.into(), pin);
            },
            &[],
        );
        assert_eq!(wrong_host.resolve().unwrap_err().code, Code::Unsupported);

        let wrong_kind = fixture(|_| {}, |index| index["kind"] = "other".into(), &[]);
        assert_eq!(wrong_kind.resolve().unwrap_err().code, Code::Format);
    }

    #[test]
    fn bundle_host_inventory_paths_hashes_and_modes_are_exact() {
        let wrong_host = fixture(
            |manifest| manifest["host"]["platform"] = "other-arm64".into(),
            |_| {},
            &[],
        );
        assert_eq!(wrong_host.resolve().unwrap_err().code, Code::Format);

        let extra = fixture(
            |_| {},
            |_| {},
            &[("resize-hfs-driver/unlisted", b"x", 0o644)],
        );
        assert_eq!(extra.resolve().unwrap_err().code, Code::Format);

        let traversal = fixture(
            |_| {},
            |_| {},
            &[("resize-hfs-driver/../escape", b"x", 0o644)],
        );
        assert_eq!(traversal.resolve().unwrap_err().code, Code::Format);

        let wrong_mode = fixture(
            |manifest| manifest["files"][0]["mode"] = "0644".into(),
            |_| {},
            &[],
        );
        assert_eq!(wrong_mode.resolve().unwrap_err().code, Code::Format);

        let wrong_hash = fixture(
            |manifest| manifest["files"][0]["sha256"] = "0".repeat(64).into(),
            |_| {},
            &[],
        );
        assert_eq!(wrong_hash.resolve().unwrap_err().code, Code::Format);
    }
}
