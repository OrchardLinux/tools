//! Durable selection of one external-resize run for one physical target.
//!
//! Discovery happens before private providers and recovery routes are
//! materialized. The registry therefore binds only the target core and run
//! UUID. The journal remains authoritative for the full release and route
//! binding.

use super::journal::{validate_target_binding, CompletedRunReceipt, TargetBinding};
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const SERVICE_DIRECTORY: &str = "external-resize-v1";
const TARGETS_DIRECTORY: &str = "targets";
const RUNS_DIRECTORY: &str = "runs";
const REGISTRY: &str = "registry.json";
const LOCK: &str = "registry.lock";
const KIND: &str = "orchard.external-resize-run-registry.v1";
const SCHEMA: u32 = 1;
const MAX_BYTES: u64 = 16 << 10;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunDisposition {
    New,
    ResumeInstall,
    ResumeQualification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPurpose {
    InstallOrResume,
    InstallAndQualify,
    PostInstallQualification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RegistryState {
    Preparing,
    Incomplete,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RegistryRecord {
    target: TargetBinding,
    active_run_id: String,
    state: RegistryState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRegistry {
    kind: String,
    schema: u32,
    target: TargetBinding,
    active_run_id: String,
    state: RegistryState,
    receipt_sha256: String,
}

/// Holds the per-target registry lock while its selected run is in use.
#[derive(Debug)]
pub struct RunLease {
    registry_directory: PathBuf,
    run_directory: PathBuf,
    journal_directory: PathBuf,
    record: RegistryRecord,
    disposition: RunDisposition,
    native_dispatch_initialization_available: bool,
    _lock: File,
}

impl RunLease {
    pub fn run_id(&self) -> &str {
        &self.record.active_run_id
    }

    pub fn directory(&self) -> &Path {
        &self.run_directory
    }

    /// The journal's dedicated child. It is absent for a new run so the
    /// journal can create and fsync its own private directory.
    pub fn journal_directory(&self) -> &Path {
        &self.journal_directory
    }

    pub fn target(&self) -> &TargetBinding {
        &self.record.target
    }

    pub fn disposition(&self) -> RunDisposition {
        self.disposition
    }

    pub(crate) fn preparing(&self) -> bool {
        self.record.state == RegistryState::Preparing
    }

    pub(crate) fn take_native_dispatch_initialization(&mut self) -> bool {
        self.record.state == RegistryState::Preparing
            && std::mem::take(&mut self.native_dispatch_initialization_available)
    }

    /// Called only after the initial native ledger and anchor are durable.
    /// No transport may be exposed before this publication succeeds.
    pub(crate) fn commit_native_dispatch_initialization(&mut self) -> Result<()> {
        if self.record.state == RegistryState::Preparing {
            let mut next = self.record.clone();
            next.state = RegistryState::Incomplete;
            persist(&self.registry_directory, &next)?;
            self.record = next;
        }
        Ok(())
    }

    /// Retains this run for installed-system qualification. Only a capability
    /// issued by the completed journal can make this transition.
    pub fn mark_completed(&mut self, completed: &CompletedRunReceipt) -> Result<()> {
        if completed.run_id != self.record.active_run_id
            || completed.target != self.record.target
            || completed.journal_directory != self.journal_directory
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the completed resize run differs from the active registry",
            ));
        }
        let mut next = self.record.clone();
        next.state = RegistryState::Completed;
        persist(&self.registry_directory, &next)?;
        self.record = next;
        self.disposition = RunDisposition::ResumeQualification;
        self.native_dispatch_initialization_available = false;
        Ok(())
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        // A child between fork and exec can still reference this descriptor.
        let _ = self._lock.unlock();
    }
}

/// Selects the one run bound to `target`, creating its private directory on
/// first use. The returned lease keeps concurrent Orchard processes out until
/// it is dropped.
pub fn open_or_create(
    state_root: &Path,
    target: &TargetBinding,
    purpose: RunPurpose,
) -> Result<RunLease> {
    validate_target_binding(target)?;
    ensure_state_root(state_root)?;
    let service = state_root.join(SERVICE_DIRECTORY);
    ensure_private_directory(&service, true)?;
    let targets = service.join(TARGETS_DIRECTORY);
    ensure_private_directory(&targets, true)?;
    let registry_directory = targets.join(&target.ecid);
    ensure_private_directory(&registry_directory, true)?;
    let runs = registry_directory.join(RUNS_DIRECTORY);
    ensure_private_directory(&runs, true)?;

    let lock = open_lock(&registry_directory)?;
    let path = registry_directory.join(REGISTRY);
    let (record, disposition) = match fs::symlink_metadata(&path) {
        Ok(_) => {
            let record = decode(&read_bounded(&path)?)?;
            if &record.target != target {
                return Err(Error::new(
                    Code::DeviceChanged,
                    "the resize run registry belongs to another target",
                ));
            }
            let disposition = match (record.state, purpose) {
                (
                    RegistryState::Preparing | RegistryState::Incomplete,
                    RunPurpose::InstallOrResume | RunPurpose::InstallAndQualify,
                ) => RunDisposition::ResumeInstall,
                (
                    RegistryState::Completed,
                    RunPurpose::InstallAndQualify | RunPurpose::PostInstallQualification,
                ) => RunDisposition::ResumeQualification,
                (RegistryState::Preparing | RegistryState::Incomplete, RunPurpose::PostInstallQualification) => {
                    return Err(Error::new(
                        Code::Refused,
                        "the resize run is incomplete and cannot qualify an installed system",
                    ))
                }
                (RegistryState::Completed, RunPurpose::InstallOrResume) => {
                    return Err(Error::new(
                        Code::Refused,
                        "the completed resize run requires explicit installed-system qualification",
                    ))
                }
            };
            (record, disposition)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            require_empty_runs(&runs)?;
            if !matches!(
                purpose,
                RunPurpose::InstallOrResume | RunPurpose::InstallAndQualify
            ) {
                return Err(Error::new(
                    Code::Refused,
                    "no completed resize run exists for installed-system qualification",
                ));
            }
            let record = RegistryRecord {
                target: target.clone(),
                active_run_id: new_run_id()?,
                state: RegistryState::Preparing,
            };
            persist(&registry_directory, &record)?;
            (record, RunDisposition::New)
        }
        Err(error) => return Err(Error::from(error).context(path.display())),
    };

    let run_directory = ensure_only_run(&runs, &record.active_run_id)?;
    let journal_directory = run_directory.join("journal");
    match fs::symlink_metadata(&journal_directory) {
        Ok(_) => validate_private_directory(&journal_directory)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Error::from(error).context(journal_directory.display())),
    }
    let native_dispatch_initialization_available = record.state == RegistryState::Preparing;
    Ok(RunLease {
        registry_directory,
        run_directory,
        journal_directory,
        record,
        disposition,
        native_dispatch_initialization_available,
        _lock: lock,
    })
}

fn persist(directory: &Path, record: &RegistryRecord) -> Result<()> {
    validate_record(record)?;
    let bytes = encode(record)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the resize run registry exceeds its size limit",
        ));
    }
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = directory.join(format!(".registry.{}.{}.tmp", std::process::id(), sequence));
    let target = directory.join(REGISTRY);
    let result = (|| {
        let mut file = create_private(&temporary)?;
        file.write_all(&bytes).context(temporary.display())?;
        file.sync_all().context(temporary.display())?;
        validate_private_file(&temporary, &file, bytes.len() as u64)?;
        fs::rename(&temporary, &target).context(target.display())?;
        sync_dir(directory)?;
        let durable = read_bounded(&target)?;
        if durable != bytes || decode(&durable)? != *record {
            return Err(format_error("the durable resize run registry changed"));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn validate_record(record: &RegistryRecord) -> Result<()> {
    validate_target_binding(&record.target)?;
    if !canonical_v4_uuid(&record.active_run_id) {
        return Err(format_error(
            "the active resize run ID is not a canonical version-4 UUID",
        ));
    }
    Ok(())
}

fn encode(record: &RegistryRecord) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(StoredRegistry {
        kind: KIND.into(),
        schema: SCHEMA,
        target: record.target.clone(),
        active_run_id: record.active_run_id.clone(),
        state: record.state,
        receipt_sha256: String::new(),
    })
    .map_err(|error| format_error(format!("cannot encode resize run registry: {error}")))?;
    value
        .as_object_mut()
        .expect("stored registry object")
        .remove("receipt_sha256");
    let receipt = hex_digest(&canonical_bytes(&value)?);
    value
        .as_object_mut()
        .expect("stored registry object")
        .insert("receipt_sha256".into(), Value::String(receipt));
    canonical_bytes(&value)
}

fn decode(bytes: &[u8]) -> Result<RegistryRecord> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        format_error(format!("the resize run registry is invalid JSON: {error}"))
    })?;
    if canonical_bytes(&value)?.as_slice() != bytes {
        return Err(format_error(
            "the resize run registry is not canonical JSON",
        ));
    }
    let mut body = value
        .as_object()
        .cloned()
        .ok_or_else(|| format_error("the resize run registry is not an object"))?;
    let receipt = body
        .remove("receipt_sha256")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| format_error("the resize run registry has no receipt"))?;
    if receipt.len() != 64 || !lower_hex(&receipt) {
        return Err(format_error("the resize run registry receipt is invalid"));
    }
    if receipt != hex_digest(&canonical_bytes(&Value::Object(body))?) {
        return Err(format_error("the resize run registry receipt is corrupt"));
    }
    let stored: StoredRegistry = serde_json::from_value(value).map_err(|error| {
        format_error(format!(
            "the resize run registry fields are invalid: {error}"
        ))
    })?;
    if stored.kind != KIND || stored.schema != SCHEMA {
        return Err(format_error(
            "the resize run registry has another kind or schema",
        ));
    }
    let record = RegistryRecord {
        target: stored.target,
        active_run_id: stored.active_run_id,
        state: stored.state,
    };
    validate_record(&record)?;
    Ok(record)
}

fn canonical_bytes(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&canonical(value.clone())).map_err(|error| {
        format_error(format!(
            "cannot encode canonical resize registry JSON: {error}"
        ))
    })
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        Value::Object(values) => {
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let mut ordered = serde_json::Map::new();
            for (key, value) in values {
                ordered.insert(key, canonical(value));
            }
            Value::Object(ordered)
        }
        value => value,
    }
}

fn ensure_only_run(runs: &Path, run_id: &str) -> Result<PathBuf> {
    let mut found = false;
    for entry in fs::read_dir(runs).context(runs.display())? {
        let entry = entry.context(runs.display())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format_error("the resize runs contain a non-UTF-8 name"))?;
        if name != run_id || found {
            return Err(format_error(
                "the resize run registry has ambiguous run directories",
            ));
        }
        found = true;
    }
    let directory = runs.join(run_id);
    if found {
        validate_private_directory(&directory)?;
    } else {
        ensure_private_directory(&directory, true)?;
    }
    sync_dir(&directory)?;
    sync_dir(runs)?;
    Ok(directory)
}

fn require_empty_runs(runs: &Path) -> Result<()> {
    if fs::read_dir(runs)
        .context(runs.display())?
        .next()
        .transpose()
        .context(runs.display())?
        .is_some()
    {
        return Err(format_error(
            "unregistered resize run directories require inspection",
        ));
    }
    Ok(())
}

fn new_run_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| Error::new(Code::Io, format!("cannot create resize run ID: {error}")))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    ))
}

fn canonical_v4_uuid(value: &str) -> bool {
    value.len() == 36
        && value.as_bytes().get(8) == Some(&b'-')
        && value.as_bytes().get(13) == Some(&b'-')
        && value.as_bytes().get(14) == Some(&b'4')
        && value.as_bytes().get(18) == Some(&b'-')
        && value
            .as_bytes()
            .get(19)
            .is_some_and(|byte| matches!(byte, b'8' | b'9' | b'a' | b'b'))
        && value.as_bytes().get(23) == Some(&b'-')
        && value.bytes().enumerate().all(|(index, byte)| {
            matches!(index, 8 | 13 | 18 | 23)
                || byte.is_ascii_digit()
                || (b'a'..=b'f').contains(&byte)
        })
}

fn open_lock(directory: &Path) -> Result<File> {
    let path = directory.join(LOCK);
    let (file, created) = match create_private_io(&path) {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => (open_private(&path)?, false),
        Err(error) => return Err(Error::from(error).context(path.display())),
    };
    if created {
        set_file_mode(&file, 0o600, &path)?;
        file.sync_all().context(path.display())?;
        sync_dir(directory)?;
    }
    validate_private_file(&path, &file, 0)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(Error::new(
            Code::Locked,
            "another process holds the resize run registry",
        )),
        Err(fs::TryLockError::Error(error)) => Err(Error::from(error).context(path.display())),
    }
}

fn ensure_private_directory(path: &Path, create: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => validate_private_directory(path),
        Err(error) if error.kind() == ErrorKind::NotFound && create => {
            let parent = path
                .parent()
                .ok_or_else(|| format_error("the resize registry directory has no parent"))?;
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            let created = match builder.create(path) {
                Ok(()) => true,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
                Err(error) => return Err(Error::from(error).context(path.display())),
            };
            if created {
                set_directory_mode(path, 0o700)?;
            }
            validate_private_directory(path)?;
            sync_dir(path)?;
            sync_dir(parent)
        }
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn ensure_state_root(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => validate_state_root(path),
        Err(error) if error.kind() == ErrorKind::NotFound => ensure_private_directory(path, true),
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn validate_state_root(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || !owned_by_current_user(&metadata)
        || group_or_other_writable(&metadata)
    {
        return Err(format_error(
            "the configured resize state root is not owner-controlled",
        ));
    }
    Ok(())
}

fn validate_private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || !mode_is(&metadata, 0o700)
        || !owned_by_current_user(&metadata)
    {
        return Err(format_error(
            "the resize run registry directory is not private",
        ));
    }
    Ok(())
}

fn create_private(path: &Path) -> Result<File> {
    let file = create_private_io(path)
        .map_err(Error::from)
        .context(path.display())?;
    set_file_mode(&file, 0o600, path)?;
    Ok(file)
}

fn create_private_io(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    private_options(&mut options, 0o600);
    options.open(path)
}

fn open_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    private_options(&mut options, 0);
    options.open(path).context(path.display())
}

#[cfg(unix)]
fn private_options(options: &mut OpenOptions, mode: u32) {
    use std::os::unix::fs::OpenOptionsExt;
    options
        .mode(mode)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
}

#[cfg(not(unix))]
fn private_options(_options: &mut OpenOptions, _mode: u32) {}

fn validate_private_file(path: &Path, file: &File, expected_len: u64) -> Result<()> {
    let named = fs::symlink_metadata(path).context(path.display())?;
    let opened = file.metadata().context(path.display())?;
    if !named.file_type().is_file()
        || named.file_type().is_symlink()
        || !mode_is(&named, 0o600)
        || !owned_by_current_user(&named)
        || named.len() != expected_len
        || !same_file(&named, &opened)
        || links(&named) != 1
    {
        return Err(format_error("the resize run registry file is not private"));
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = open_private(path)?;
    let length = file.metadata().context(path.display())?.len();
    if length == 0 || length > MAX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "the resize run registry has an invalid size",
        ));
    }
    validate_private_file(path, &file, length)?;
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    if bytes.len() as u64 != length {
        return Err(format_error(
            "the resize run registry changed while it was read",
        ));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}

#[cfg(not(unix))]
fn same_file(_left: &fs::Metadata, _right: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn links(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.nlink()
}

#[cfg(not(unix))]
fn links(_metadata: &fs::Metadata) -> u64 {
    1
}

#[cfg(unix)]
fn owned_by_current_user(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_current_user(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn mode_is(metadata: &fs::Metadata, expected: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777 == expected
}

#[cfg(unix)]
fn group_or_other_writable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o022 != 0
}

#[cfg(not(unix))]
fn group_or_other_writable(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(not(unix))]
fn mode_is(_metadata: &fs::Metadata, _expected: u32) -> bool {
    true
}

fn set_directory_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).context(path.display())?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn set_file_mode(file: &File, mode: u32, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .context(path.display())?;
    }
    #[cfg(not(unix))]
    let _ = (file, mode, path);
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|file| file.sync_all())
        .context(path.display())?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn target() -> TargetBinding {
        TargetBinding {
            board: "p105".into(),
            hardware_model: "p105ap".into(),
            product: "iPad2,5".into(),
            ios_build: "13G36".into(),
            ecid: "0xaaaabbbbccc".into(),
            capacity_bytes: 64_000_000_000,
        }
    }

    fn registry_directory(root: &Path, target: &TargetBinding) -> PathBuf {
        root.join(SERVICE_DIRECTORY)
            .join(TARGETS_DIRECTORY)
            .join(&target.ecid)
    }

    fn install(root: &Path) -> Result<RunLease> {
        open_or_create(root, &target(), RunPurpose::InstallOrResume)
    }

    fn install_and_qualify(root: &Path) -> Result<RunLease> {
        open_or_create(root, &target(), RunPurpose::InstallAndQualify)
    }

    fn qualify(root: &Path) -> Result<RunLease> {
        open_or_create(root, &target(), RunPurpose::PostInstallQualification)
    }

    #[test]
    fn creates_resumes_and_reuses_one_completed_run() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let selected = install_and_qualify(&root).unwrap();
        assert_eq!(selected.disposition(), RunDisposition::New);
        assert!(canonical_v4_uuid(selected.run_id()));
        assert_eq!(selected.target(), &target());
        assert!(selected.directory().is_dir());
        let run_id = selected.run_id().to_owned();
        drop(selected);

        let mut resumed = install_and_qualify(&root).unwrap();
        assert_eq!(resumed.disposition(), RunDisposition::ResumeInstall);
        assert_eq!(resumed.run_id(), run_id);
        let completed = CompletedRunReceipt::for_test(
            run_id.clone(),
            target(),
            resumed.journal_directory().to_owned(),
        );
        resumed.mark_completed(&completed).unwrap();
        assert_eq!(resumed.disposition(), RunDisposition::ResumeQualification);
        drop(resumed);

        let qualified = install_and_qualify(&root).unwrap();
        assert_eq!(qualified.disposition(), RunDisposition::ResumeQualification);
        assert_eq!(qualified.run_id(), run_id);
        drop(qualified);
        assert_eq!(
            qualify(&root).unwrap().disposition(),
            RunDisposition::ResumeQualification
        );
        assert_eq!(install(&root).unwrap_err().code, Code::Refused);
    }

    #[test]
    fn qualification_requires_an_explicit_completed_run() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        assert_eq!(qualify(&root).unwrap_err().code, Code::Refused);

        let selected = install(&root).unwrap();
        drop(selected);
        assert_eq!(qualify(&root).unwrap_err().code, Code::Refused);
    }

    #[test]
    fn lock_and_completed_receipt_are_bound_to_one_run() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let mut selected = install(&root).unwrap();
        assert_eq!(install(&root).unwrap_err().code, Code::Locked);

        let wrong = CompletedRunReceipt::for_test(
            "12345678-1234-4234-8234-123456789abc".into(),
            target(),
            selected.journal_directory().to_owned(),
        );
        assert_eq!(
            selected.mark_completed(&wrong).unwrap_err().code,
            Code::DeviceChanged
        );
        let wrong_directory = CompletedRunReceipt::for_test(
            selected.run_id().to_owned(),
            target(),
            root.join("another-journal"),
        );
        assert_eq!(
            selected.mark_completed(&wrong_directory).unwrap_err().code,
            Code::DeviceChanged
        );
        // Keep the same open file description alive as a forked child would.
        let inherited_lock = selected._lock.try_clone().unwrap();
        drop(selected);
        assert_eq!(
            install(&root).unwrap().disposition(),
            RunDisposition::ResumeInstall
        );
        drop(inherited_lock);
    }

    #[test]
    fn digest_noncanonical_json_and_extra_run_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let selected = install(&root).unwrap();
        let directory = registry_directory(&root, &target());
        let registry = directory.join(REGISTRY);
        let run_id = selected.run_id().to_owned();
        drop(selected);

        let original = fs::read(&registry).unwrap();
        let mut corrupt = original.clone();
        let index = corrupt.iter().position(|byte| *byte == b'a').unwrap();
        corrupt[index] = b'b';
        fs::write(&registry, &corrupt).unwrap();
        assert!(install(&root).is_err());

        fs::write(&registry, &original).unwrap();
        let value: Value = serde_json::from_slice(&original).unwrap();
        fs::write(&registry, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        assert!(install(&root).is_err());

        fs::write(&registry, &original).unwrap();
        let extra = directory
            .join(RUNS_DIRECTORY)
            .join("12345678-1234-4234-8234-123456789abc");
        ensure_private_directory(&extra, true).unwrap();
        let error = install(&root).unwrap_err();
        assert_eq!(error.code, Code::Format);
        assert_ne!(extra.file_name().unwrap(), run_id.as_str());
    }

    #[test]
    fn canonical_registry_for_another_target_is_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let selected = install(&root).unwrap();
        let directory = registry_directory(&root, &target());
        let mut other = target();
        other.ecid = "0xaaaabbbbccd".into();
        let record = RegistryRecord {
            target: other,
            active_run_id: selected.run_id().to_owned(),
            state: RegistryState::Incomplete,
        };
        drop(selected);
        fs::write(directory.join(REGISTRY), encode(&record).unwrap()).unwrap();
        assert_eq!(install(&root).unwrap_err().code, Code::DeviceChanged);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_hardlinks_and_unsafe_modes_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let selected = install(&root).unwrap();
        let directory = registry_directory(&root, &target());
        let registry = directory.join(REGISTRY);
        let run = selected.directory().to_owned();
        drop(selected);

        fs::set_permissions(&registry, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(install(&root).is_err());
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o600)).unwrap();

        let linked = temporary.path().join("linked-registry");
        fs::hard_link(&registry, &linked).unwrap();
        assert!(install(&root).is_err());
        fs::remove_file(&linked).unwrap();

        fs::remove_dir(&run).unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &run).unwrap();
        assert!(install(&root).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn state_and_registry_symlinks_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let root = temporary.path().join("state");
        symlink(&outside, &root).unwrap();
        assert!(install(&root).is_err());

        fs::remove_file(&root).unwrap();
        let selected = install(&root).unwrap();
        let directory = registry_directory(&root, &target());
        let registry = directory.join(REGISTRY);
        let copy = temporary.path().join("registry-copy");
        fs::copy(&registry, &copy).unwrap();
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o600)).unwrap();
        drop(selected);
        fs::remove_file(&registry).unwrap();
        symlink(&copy, &registry).unwrap();
        assert!(install(&root).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn owner_controlled_cache_root_is_accepted_but_writable_root_is_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let selected = install(&root).unwrap();
        drop(selected);

        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(install(&root).is_err());
    }

    #[test]
    fn registry_is_canonical_and_owner_private() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let selected = install(&root).unwrap();
        let directory = registry_directory(&root, &target());
        let bytes = fs::read(directory.join(REGISTRY)).unwrap();
        assert_eq!(decode(&bytes).unwrap().active_run_id, selected.run_id());
        assert_eq!(
            canonical_bytes(&serde_json::from_slice(&bytes).unwrap()).unwrap(),
            bytes
        );
        #[cfg(unix)]
        {
            assert_eq!(
                fs::metadata(&directory).unwrap().permissions().mode() & 0o7777,
                0o700
            );
            assert_eq!(
                fs::metadata(directory.join(REGISTRY))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                0o600
            );
            assert_eq!(
                fs::metadata(directory.join(LOCK))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                0o600
            );
            assert_eq!(
                fs::metadata(selected.directory())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                0o700
            );
        }
    }

    #[test]
    fn truncated_or_oversized_registry_is_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        let selected = install(&root).unwrap();
        let registry = registry_directory(&root, &target()).join(REGISTRY);
        drop(selected);

        File::create(&registry).unwrap();
        assert_eq!(install(&root).unwrap_err().code, Code::TooLarge);

        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&registry)
            .unwrap();
        file.write_all(&vec![b'x'; (MAX_BYTES + 1) as usize])
            .unwrap();
        file.sync_all().unwrap();
        assert_eq!(install(&root).unwrap_err().code, Code::TooLarge);
    }
}
