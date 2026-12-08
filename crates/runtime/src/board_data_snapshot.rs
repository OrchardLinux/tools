//! A durable, private snapshot of the board data used by one install run.

use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::Mutex;

const DIRECTORY: &str = "board-data";
const MANIFEST: &str = ".orchard-board-data.json";
const KIND: &str = "orchard.board-data-snapshot.v1";
const SCHEMA: u32 = 1;
const BUFFER: usize = 128 << 10;
const MAX_FILE_BYTES: u64 = 32 << 20;
const MAX_TOTAL_BYTES: u64 = 256 << 20;
const MAX_MANIFEST_BYTES: u64 = 16 << 20;
pub(crate) const MAX_FILES: usize = 16_384;
pub(crate) const MAX_ENTRIES: usize = 32_768;
pub(crate) const MAX_DEPTH: usize = 32;
const REQUIRED_DIRECTORIES: &[&str] = &["chips", "devices", "platforms"];
const OPTIONAL_FILES: &[&str] = &["boot-paths.toml", "features.toml", "routes.toml"];
static TEMPORARY: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static FAIL_PARENT_SYNC: Mutex<Option<PathBuf>> = Mutex::new(None);

#[derive(Default)]
struct EntryBudget {
    entries: usize,
    files: usize,
    bytes: u64,
}

impl EntryBudget {
    fn observe(&mut self, relative: &Path, file_bytes: Option<u64>) -> Result<()> {
        if relative.components().count() > MAX_DEPTH {
            return Err(Error::new(
                Code::TooLarge,
                "board-data directory nesting is too deep",
            ));
        }
        self.entries = self
            .entries
            .checked_add(1)
            .ok_or_else(|| Error::new(Code::TooLarge, "board-data entry count overflow"))?;
        if self.entries > MAX_ENTRIES {
            return Err(Error::new(
                Code::TooLarge,
                "board-data contains too many entries",
            ));
        }
        if let Some(bytes) = file_bytes {
            self.files = self
                .files
                .checked_add(1)
                .ok_or_else(|| Error::new(Code::TooLarge, "board-data file count overflow"))?;
            if self.files > MAX_FILES {
                return Err(Error::new(
                    Code::TooLarge,
                    "board-data contains too many files",
                ));
            }
            self.bytes = self
                .bytes
                .checked_add(bytes)
                .ok_or_else(|| Error::new(Code::TooLarge, "board-data size overflow"))?;
            if self.bytes > MAX_TOTAL_BYTES {
                return Err(Error::new(
                    Code::TooLarge,
                    "board-data contains too many bytes",
                ));
            }
        }
        Ok(())
    }
}

/// The public identity of the input used to create a board-data snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SourceReceipt {
    Explicit { inventory_sha256: String },
    Archive { bytes: u64, sha256: String },
}

/// The path-free receipt suitable for a durable run binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub inventory_sha256: String,
    pub file_count: u64,
    pub total_bytes: u64,
    pub source: SourceReceipt,
}

/// One immutable run-local tree and the source it must continue to match.
#[derive(Debug, Clone)]
pub struct Snapshot {
    root: PathBuf,
    source: Source,
    receipt: Receipt,
}

#[derive(Debug, Clone)]
enum Source {
    Explicit(PathBuf),
    Archive {
        path: PathBuf,
        bytes: u64,
        sha256: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileReceipt {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    kind: String,
    schema: u32,
    receipt: Receipt,
    files: Vec<FileReceipt>,
}

#[derive(Serialize)]
struct Inventory<'a> {
    kind: &'static str,
    schema: u32,
    files: &'a [FileReceipt],
}

impl Snapshot {
    /// The root every clone of the prepared executor must use.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The path-free durable receipt for the coordinator journal.
    pub fn receipt(&self) -> &Receipt {
        &self.receipt
    }

    /// Opens the exact authenticated bytes named by this snapshot. The
    /// returned catalog retains those bytes, so later workers do not reopen
    /// mutable paths in the private run directory.
    pub fn catalog(&self) -> Result<orchard_boards::catalog::Catalog> {
        self.require_unchanged()?;
        let manifest = read_and_verify_manifest(&self.root)?;
        if manifest.receipt != self.receipt {
            return Err(changed("the frozen board-data receipt changed"));
        }
        let mut files = BTreeMap::new();
        for expected in &manifest.files {
            let relative = PathBuf::from(&expected.path);
            let (actual, bytes) = read_frozen_member(&self.root.join(&relative), &relative)?;
            if &actual != expected {
                return Err(changed(format!(
                    "board-data member {} changed while retained",
                    relative.display()
                )));
            }
            files.insert(relative, bytes);
        }
        if files.len() != manifest.files.len() {
            return Err(changed("the frozen board-data inventory changed"));
        }
        orchard_boards::catalog::Catalog::from_files(&self.root, files)
    }

    /// Reauthenticates the original source and every frozen member.
    pub fn require_unchanged(&self) -> Result<()> {
        let manifest = read_and_verify_manifest(&self.root)?;
        if manifest.receipt != self.receipt {
            return Err(changed("the frozen board-data receipt changed"));
        }
        match &self.source {
            Source::Explicit(root) => {
                let files = scan_source(root)?;
                let source = SourceReceipt::Explicit {
                    inventory_sha256: inventory_sha256(&files)?,
                };
                if source != self.receipt.source {
                    return Err(changed("the explicit board data changed"));
                }
            }
            Source::Archive {
                path,
                bytes,
                sha256,
            } => {
                verify_archive(path, *bytes, sha256)?;
            }
        }
        Ok(())
    }
}

/// Freezes an explicit board-data checkout below an owner-only run directory.
pub fn freeze_explicit(source: &Path, run_directory: &Path) -> Result<Snapshot> {
    if !source.is_absolute() {
        return Err(Error::new(
            Code::InvalidInput,
            "board-data source path is not absolute",
        ));
    }
    require_private_directory(run_directory, "resize run directory")?;
    let source = fs::canonicalize(source).context(source.display())?;
    if source.to_str().is_none() {
        return Err(Error::new(
            Code::InvalidInput,
            "canonical board-data source path is not UTF-8",
        ));
    }
    let files = scan_source(&source)?;
    let source_receipt = SourceReceipt::Explicit {
        inventory_sha256: inventory_sha256(&files)?,
    };
    freeze(
        Source::Explicit(source.clone()),
        source_receipt,
        run_directory,
        |staging| copy_source(&source, staging),
    )
}

/// Freezes a verified release archive without trusting its mutable cache
/// extraction marker.
pub fn freeze_archive(
    archive: &Path,
    bytes: u64,
    sha256: &str,
    run_directory: &Path,
) -> Result<Snapshot> {
    if !archive.is_absolute() || !valid_sha256(sha256) || bytes == 0 {
        return Err(Error::new(
            Code::InvalidInput,
            "board-data archive receipt is invalid",
        ));
    }
    require_private_directory(run_directory, "resize run directory")?;
    let archive = fs::canonicalize(archive).context(archive.display())?;
    let archive_bytes = verify_archive(&archive, bytes, sha256)?;
    let source_receipt = SourceReceipt::Archive {
        bytes,
        sha256: sha256.into(),
    };
    freeze(
        Source::Archive {
            path: archive,
            bytes,
            sha256: sha256.into(),
        },
        source_receipt,
        run_directory,
        |staging| {
            crate::exec::unpack_board_data(&archive_bytes, staging)?;
            harden_tree(staging)
        },
    )
}

fn freeze(
    source: Source,
    source_receipt: SourceReceipt,
    run_directory: &Path,
    populate: impl FnOnce(&Path) -> Result<()>,
) -> Result<Snapshot> {
    let destination = run_directory.join(DIRECTORY);
    require_no_stale_staging(run_directory)?;
    match fs::symlink_metadata(&destination) {
        Ok(metadata) => {
            if !metadata.file_type().is_dir() {
                return Err(Error::new(
                    Code::Refused,
                    "the retained board-data snapshot is not a directory",
                ));
            }
            let manifest = read_and_verify_manifest(&destination)?;
            if manifest.receipt.source != source_receipt {
                return Err(changed(
                    "the retained board-data snapshot names another source",
                ));
            }
            let snapshot = Snapshot {
                root: destination,
                source,
                receipt: manifest.receipt,
            };
            snapshot.require_unchanged()?;
            sync_publication_parent(run_directory)?;
            return Ok(snapshot);
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Error::from(error).context(destination.display())),
    }

    let staging = create_staging(run_directory)?;
    let result = (|| {
        populate(&staging)?;
        let files = scan_frozen_files(&staging, false)?;
        let receipt = receipt(source_receipt, &files)?;
        write_manifest(
            &staging,
            &Manifest {
                kind: KIND.into(),
                schema: SCHEMA,
                receipt: receipt.clone(),
                files,
            },
        )?;
        sync_tree(&staging)?;
        fs::rename(&staging, &destination).context(destination.display())?;
        sync_publication_parent(run_directory)?;
        let snapshot = Snapshot {
            root: destination,
            source,
            receipt,
        };
        snapshot.require_unchanged()?;
        Ok(snapshot)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn require_no_stale_staging(run_directory: &Path) -> Result<()> {
    let prefix = format!(".{DIRECTORY}.new-");
    for (name, _) in directory_entries(run_directory, Path::new("."))? {
        if name.starts_with(&prefix) {
            return Err(Error::new(
                Code::Refused,
                "an interrupted board-data publication needs inspection",
            ));
        }
    }
    Ok(())
}

fn receipt(source: SourceReceipt, files: &[FileReceipt]) -> Result<Receipt> {
    let total_bytes = files.iter().try_fold(0u64, |total, file| {
        total
            .checked_add(file.bytes)
            .ok_or_else(|| Error::new(Code::TooLarge, "board-data size overflow"))
    })?;
    if files.is_empty() || files.len() > MAX_FILES || total_bytes > MAX_TOTAL_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "board-data snapshot has an invalid total size",
        ));
    }
    let inventory_sha256 = inventory_sha256(files)?;
    if matches!(
        &source,
        SourceReceipt::Explicit {
            inventory_sha256: source_sha256
        } if source_sha256 != &inventory_sha256
    ) {
        return Err(changed(
            "the explicit board data changed while it was frozen",
        ));
    }
    Ok(Receipt {
        inventory_sha256,
        file_count: files.len() as u64,
        total_bytes,
        source,
    })
}

fn inventory_sha256(files: &[FileReceipt]) -> Result<String> {
    let bytes = serde_json::to_vec(&Inventory {
        kind: KIND,
        schema: SCHEMA,
        files,
    })
    .map_err(|error| Error::new(Code::Format, error.to_string()))?;
    Ok(hex(&Sha256::digest(bytes)))
}

fn create_staging(parent: &Path) -> Result<PathBuf> {
    for _ in 0..32 {
        let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".{DIRECTORY}.new-{}-{sequence}",
            std::process::id()
        ));
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::from(error).context(path.display())),
        }
    }
    Err(Error::new(
        Code::Io,
        "could not allocate a board-data staging directory",
    ))
}

fn copy_source(source: &Path, destination: &Path) -> Result<()> {
    let mut budget = EntryBudget::default();
    for name in REQUIRED_DIRECTORIES {
        budget.observe(Path::new(name), None)?;
        copy_directory(
            &source.join(name),
            &destination.join(name),
            Path::new(name),
            &mut budget,
        )?;
    }
    for name in OPTIONAL_FILES {
        let from = source.join(name);
        match fs::symlink_metadata(&from) {
            Ok(_) => {
                copy_file(&from, &destination.join(name), Path::new(name), &mut budget)?;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(Error::from(error).context(from.display())),
        }
    }
    Ok(())
}

fn copy_directory(
    source: &Path,
    destination: &Path,
    relative: &Path,
    budget: &mut EntryBudget,
) -> Result<()> {
    let before = source_directory_metadata(source, relative)?;
    DirBuilder::new()
        .mode(0o700)
        .create(destination)
        .context(destination.display())?;
    let mut entries = directory_entries(source, relative)?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, path) in entries {
        let child_relative = relative.join(&name);
        let metadata = fs::symlink_metadata(&path).context(path.display())?;
        if metadata.file_type().is_dir() {
            budget.observe(&child_relative, None)?;
            copy_directory(&path, &destination.join(&name), &child_relative, budget)?;
        } else if metadata.file_type().is_file() {
            copy_file(&path, &destination.join(&name), &child_relative, budget)?;
        } else {
            return Err(unsafe_entry(&child_relative));
        }
    }
    require_same_metadata(&before, &fs::symlink_metadata(source)?, relative)?;
    Ok(())
}

fn copy_file(
    source: &Path,
    destination: &Path,
    relative: &Path,
    budget: &mut EntryBudget,
) -> Result<()> {
    let before = fs::symlink_metadata(source).context(source.display())?;
    require_source_file(&before, relative)?;
    budget.observe(relative, Some(before.len()))?;
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)
        .context(source.display())?;
    let opened = input.metadata().context(source.display())?;
    require_same_metadata(&before, &opened, relative)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .context(destination.display())?;
    let mut copied = 0u64;
    let mut buffer = [0u8; BUFFER];
    loop {
        let count = input.read(&mut buffer).context(source.display())?;
        if count == 0 {
            break;
        }
        copied = copied
            .checked_add(count as u64)
            .ok_or_else(|| Error::new(Code::TooLarge, "board-data size overflow"))?;
        if copied > MAX_FILE_BYTES || copied > before.len() {
            return Err(changed(format!(
                "board-data member {} changed while copied",
                relative.display()
            )));
        }
        output
            .write_all(&buffer[..count])
            .context(destination.display())?;
    }
    if copied != before.len() {
        return Err(changed(format!(
            "board-data member {} changed while copied",
            relative.display()
        )));
    }
    output.sync_all().context(destination.display())?;
    let after_open = input.metadata().context(source.display())?;
    let after_name = fs::symlink_metadata(source).context(source.display())?;
    require_same_metadata(&before, &after_open, relative)?;
    require_same_metadata(&before, &after_name, relative)
}

fn scan_source(root: &Path) -> Result<Vec<FileReceipt>> {
    let temporary = tempfile_directory_for_scan()?;
    let result = copy_source(root, &temporary).and_then(|()| scan_frozen_files(&temporary, false));
    let _ = fs::remove_dir_all(&temporary);
    result
}

fn tempfile_directory_for_scan() -> Result<PathBuf> {
    let base = std::env::temp_dir();
    for _ in 0..32 {
        let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(
            ".orchard-board-data-scan-{}-{sequence}",
            std::process::id()
        ));
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::from(error).context(path.display())),
        }
    }
    Err(Error::new(
        Code::Io,
        "could not allocate a board-data scan directory",
    ))
}

fn scan_frozen_files(root: &Path, require_manifest: bool) -> Result<Vec<FileReceipt>> {
    require_frozen_root(root, require_manifest)?;
    let mut budget = EntryBudget::default();
    let mut files = Vec::new();
    for name in REQUIRED_DIRECTORIES {
        budget.observe(Path::new(name), None)?;
        scan_frozen_directory(&root.join(name), Path::new(name), &mut files, &mut budget)?;
    }
    for name in OPTIONAL_FILES {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                files.push(read_frozen_file(&path, Path::new(name), &mut budget)?);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(Error::from(error).context(path.display())),
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    if files.windows(2).any(|pair| pair[0].path == pair[1].path) {
        return Err(Error::new(
            Code::Refused,
            "board-data snapshot contains a duplicate member",
        ));
    }
    Ok(files)
}

fn scan_frozen_directory(
    directory: &Path,
    relative: &Path,
    files: &mut Vec<FileReceipt>,
    budget: &mut EntryBudget,
) -> Result<()> {
    let before = frozen_directory_metadata(directory, relative)?;
    let mut entries = directory_entries(directory, relative)?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, path) in entries {
        let child_relative = relative.join(&name);
        let metadata = fs::symlink_metadata(&path).context(path.display())?;
        if metadata.file_type().is_dir() {
            budget.observe(&child_relative, None)?;
            scan_frozen_directory(&path, &child_relative, files, budget)?;
        } else if metadata.file_type().is_file() {
            files.push(read_frozen_file(&path, &child_relative, budget)?);
        } else {
            return Err(unsafe_entry(&child_relative));
        }
    }
    require_same_metadata(&before, &fs::symlink_metadata(directory)?, relative)
}

fn read_frozen_file(
    path: &Path,
    relative: &Path,
    budget: &mut EntryBudget,
) -> Result<FileReceipt> {
    read_frozen_member_with_budget(path, relative, Some(budget)).map(|(receipt, _)| receipt)
}

fn read_frozen_member(path: &Path, relative: &Path) -> Result<(FileReceipt, Vec<u8>)> {
    read_frozen_member_with_budget(path, relative, None)
}

fn read_frozen_member_with_budget(
    path: &Path,
    relative: &Path,
    budget: Option<&mut EntryBudget>,
) -> Result<(FileReceipt, Vec<u8>)> {
    let before = fs::symlink_metadata(path).context(path.display())?;
    if !before.file_type().is_file()
        || before.uid() != effective_uid()
        || before.nlink() != 1
        || before.mode() & 0o7777 != 0o600
        || before.len() > MAX_FILE_BYTES
    {
        return Err(unsafe_entry(relative));
    }
    if let Some(budget) = budget {
        budget.observe(relative, Some(before.len()))?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    require_same_metadata(&before, &file.metadata()?, relative)?;
    let mut digest = Sha256::new();
    let mut bytes = Vec::with_capacity(before.len() as usize);
    let mut total = 0u64;
    let mut buffer = [0u8; BUFFER];
    loop {
        let count = file.read(&mut buffer).context(path.display())?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or_else(|| Error::new(Code::TooLarge, "board-data size overflow"))?;
        if total > before.len() || total > MAX_FILE_BYTES {
            return Err(changed(format!(
                "board-data member {} changed while read",
                relative.display()
            )));
        }
        digest.update(&buffer[..count]);
        bytes.extend_from_slice(&buffer[..count]);
    }
    if total != before.len() {
        return Err(changed(format!(
            "board-data member {} changed while read",
            relative.display()
        )));
    }
    require_same_metadata(&before, &file.metadata()?, relative)?;
    require_same_metadata(&before, &fs::symlink_metadata(path)?, relative)?;
    Ok((
        FileReceipt {
            path: path_text(relative)?,
            bytes: total,
            sha256: hex(&digest.finalize()),
        },
        bytes,
    ))
}

fn read_and_verify_manifest(root: &Path) -> Result<Manifest> {
    let path = root.join(MANIFEST);
    let metadata = fs::symlink_metadata(&path).context(path.display())?;
    if !metadata.file_type().is_file()
        || metadata.uid() != effective_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o600
        || metadata.len() == 0
        || metadata.len() > MAX_MANIFEST_BYTES
    {
        return Err(Error::new(
            Code::Refused,
            "board-data snapshot manifest has unsafe metadata",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .context(path.display())?;
    require_same_metadata(&metadata, &file.metadata()?, Path::new(MANIFEST))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    if bytes.len() as u64 != metadata.len() {
        return Err(changed("the board-data snapshot manifest changed"));
    }
    require_same_metadata(
        &metadata,
        &fs::symlink_metadata(&path)?,
        Path::new(MANIFEST),
    )?;
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|error| Error::new(Code::Format, error.to_string()).context(path.display()))?;
    if manifest.kind != KIND || manifest.schema != SCHEMA {
        return Err(Error::new(
            Code::Format,
            "board-data snapshot manifest has another schema",
        ));
    }
    let actual = scan_frozen_files(root, true)?;
    if manifest.files != actual
        || manifest.receipt != receipt(manifest.receipt.source.clone(), &actual)?
    {
        return Err(changed("the board-data snapshot inventory changed"));
    }
    Ok(manifest)
}

fn write_manifest(root: &Path, manifest: &Manifest) -> Result<()> {
    let bytes = serde_json::to_vec(manifest)
        .map_err(|error| Error::new(Code::Format, error.to_string()))?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            "board-data snapshot manifest is too large",
        ));
    }
    let path = root.join(MANIFEST);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .context(path.display())?;
    file.write_all(&bytes).context(path.display())?;
    file.sync_all().context(path.display())
}

fn harden_tree(root: &Path) -> Result<()> {
    let mut budget = EntryBudget::default();
    for name in REQUIRED_DIRECTORIES {
        budget.observe(Path::new(name), None)?;
        harden_directory(&root.join(name), Path::new(name), &mut budget)?;
    }
    for name in OPTIONAL_FILES {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                budget.observe(Path::new(name), Some(metadata.len()))?;
                require_plain_archive_file(&metadata, Path::new(name))?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                    .context(path.display())?;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(Error::from(error).context(path.display())),
        }
    }
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).context(root.display())
}

fn harden_directory(directory: &Path, relative: &Path, budget: &mut EntryBudget) -> Result<()> {
    let metadata = fs::symlink_metadata(directory).context(directory.display())?;
    if !metadata.file_type().is_dir() {
        return Err(unsafe_entry(relative));
    }
    for (name, path) in directory_entries(directory, relative)? {
        let child_relative = relative.join(&name);
        let metadata = fs::symlink_metadata(&path).context(path.display())?;
        if metadata.file_type().is_dir() {
            budget.observe(&child_relative, None)?;
            harden_directory(&path, &child_relative, budget)?;
        } else {
            budget.observe(&child_relative, Some(metadata.len()))?;
            require_plain_archive_file(&metadata, &child_relative)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .context(path.display())?;
        }
    }
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).context(directory.display())
}

fn require_plain_archive_file(metadata: &fs::Metadata, relative: &Path) -> Result<()> {
    if !metadata.file_type().is_file() || metadata.nlink() != 1 || metadata.len() > MAX_FILE_BYTES {
        return Err(unsafe_entry(relative));
    }
    Ok(())
}

fn verify_archive(path: &Path, expected_bytes: u64, expected_sha256: &str) -> Result<Vec<u8>> {
    let before = fs::symlink_metadata(path).context(path.display())?;
    if !before.file_type().is_file()
        || before.nlink() != 1
        || before.len() != expected_bytes
        || before.len() > MAX_TOTAL_BYTES
    {
        return Err(Error::new(
            Code::Refused,
            "board-data archive has unsafe metadata",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    require_same_metadata(&before, &file.metadata()?, Path::new("board-data archive"))?;
    let mut bytes = Vec::with_capacity(expected_bytes as usize);
    file.take(expected_bytes + 1)
        .read_to_end(&mut bytes)
        .context(path.display())?;
    if bytes.len() as u64 != expected_bytes || hex(&Sha256::digest(&bytes)) != expected_sha256 {
        return Err(changed("the board-data archive changed"));
    }
    require_same_metadata(
        &before,
        &fs::symlink_metadata(path)?,
        Path::new("board-data archive"),
    )?;
    Ok(bytes)
}

fn require_frozen_root(root: &Path, require_manifest: bool) -> Result<()> {
    require_private_directory(root, "frozen board-data directory")?;
    let allowed = REQUIRED_DIRECTORIES
        .iter()
        .chain(OPTIONAL_FILES.iter())
        .copied()
        .chain(require_manifest.then_some(MANIFEST))
        .collect::<BTreeSet<_>>();
    let members = directory_entries(root, Path::new("."))?;
    if members
        .iter()
        .any(|(name, _)| !allowed.contains(name.as_str()))
        || (require_manifest && !members.iter().any(|(name, _)| name == MANIFEST))
    {
        return Err(Error::new(
            Code::Refused,
            "frozen board-data directory has another inventory",
        ));
    }
    Ok(())
}

fn directory_entries(directory: &Path, relative: &Path) -> Result<Vec<(String, PathBuf)>> {
    fs::read_dir(directory)
        .context(directory.display())?
        .map(|entry| {
            let entry = entry.context(directory.display())?;
            let name = entry.file_name().into_string().map_err(|_| {
                Error::new(
                    Code::Refused,
                    format!(
                        "board-data directory {} contains a non-UTF-8 member",
                        relative.display()
                    ),
                )
            })?;
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
                return Err(Error::new(
                    Code::Refused,
                    "board-data contains an invalid member name",
                ));
            }
            Ok((name, entry.path()))
        })
        .collect()
}

fn source_directory_metadata(path: &Path, relative: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o755
    {
        return Err(unsafe_entry(relative));
    }
    Ok(metadata)
}

fn frozen_directory_metadata(path: &Path, relative: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(unsafe_entry(relative));
    }
    Ok(metadata)
}

fn require_source_file(metadata: &fs::Metadata, relative: &Path) -> Result<()> {
    if !metadata.file_type().is_file()
        || metadata.uid() != effective_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o644
        || metadata.len() > MAX_FILE_BYTES
    {
        return Err(unsafe_entry(relative));
    }
    Ok(())
}

fn require_same_metadata(
    expected: &fs::Metadata,
    actual: &fs::Metadata,
    relative: &Path,
) -> Result<()> {
    if expected.dev() != actual.dev()
        || expected.ino() != actual.ino()
        || expected.file_type() != actual.file_type()
        || expected.len() != actual.len()
        || expected.uid() != actual.uid()
        || expected.nlink() != actual.nlink()
        || expected.mode() != actual.mode()
        || expected.mtime() != actual.mtime()
        || expected.mtime_nsec() != actual.mtime_nsec()
        || expected.ctime() != actual.ctime()
        || expected.ctime_nsec() != actual.ctime_nsec()
    {
        return Err(changed(format!(
            "board-data member {} changed while inspected",
            relative.display()
        )));
    }
    Ok(())
}

fn require_private_directory(path: &Path, name: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(Error::new(
            Code::Refused,
            format!("{name} is not an owned mode-0700 directory"),
        ));
    }
    Ok(())
}

fn sync_tree(directory: &Path) -> Result<()> {
    for (_, path) in directory_entries(directory, Path::new("."))? {
        if fs::symlink_metadata(&path)?.file_type().is_dir() {
            sync_tree(&path)?;
        } else {
            File::open(&path)
                .and_then(|file| file.sync_all())
                .context(path.display())?;
        }
    }
    sync_directory(directory)
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .context(path.display())
}

fn sync_publication_parent(path: &Path) -> Result<()> {
    #[cfg(test)]
    {
        let mut fail = FAIL_PARENT_SYNC.lock().expect("parent sync fault lock");
        if fail.as_deref() == Some(path) {
            *fail = None;
            return Err(Error::new(
                Code::Io,
                "injected board-data parent sync failure",
            ));
        }
    }
    sync_directory(path)
}

#[cfg(test)]
fn write_fixture_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new(Code::Refused, "board-data path is not UTF-8"))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unsafe_entry(relative: &Path) -> Error {
    Error::new(
        Code::Refused,
        format!(
            "board-data member {} has unsafe metadata",
            relative.display()
        ),
    )
}

fn changed(message: impl Into<String>) -> Error {
    Error::new(Code::DeviceChanged, message.into())
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::tar::{write, Entry};
    #[cfg(not(target_os = "macos"))]
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn private_directory() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        directory
    }

    fn source(root: &Path) -> PathBuf {
        let data = root.join("source");
        write_fixture_file(&data.join("devices/p105/device.toml"), b"device").unwrap();
        write_fixture_file(&data.join("devices/p105/boot.json"), b"boot").unwrap();
        write_fixture_file(&data.join("chips/s5l8942x.toml"), b"chip").unwrap();
        write_fixture_file(&data.join("platforms/apple-armv7.toml"), b"platform").unwrap();
        write_fixture_file(&data.join("features.toml"), b"features").unwrap();
        data
    }

    fn archive() -> Vec<u8> {
        let tar = write(&[
            Entry {
                path: "devices/p105/device.toml".into(),
                mode: 0o644,
                data: b"device",
            },
            Entry {
                path: "chips/s5l8942x.toml".into(),
                mode: 0o644,
                data: b"chip",
            },
            Entry {
                path: "platforms/apple-armv7.toml".into(),
                mode: 0o644,
                data: b"platform",
            },
        ])
        .unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn freezes_reopens_and_reauthenticates_an_explicit_tree() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();

        let snapshot = freeze_explicit(&source, &run).unwrap();
        assert_eq!(snapshot.receipt().file_count, 5);
        assert_eq!(snapshot.root(), run.join(DIRECTORY));
        snapshot.require_unchanged().unwrap();
        let reopened = freeze_explicit(&source, &run).unwrap();
        assert_eq!(reopened.receipt(), snapshot.receipt());

        fs::write(source.join("devices/p105/device.toml"), b"changed").unwrap();
        assert_eq!(
            snapshot.require_unchanged().unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn frozen_tampering_and_extra_members_are_refused() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = freeze_explicit(&source, &run).unwrap();
        let frozen = snapshot.root().join("devices/p105/device.toml");

        fs::write(&frozen, b"changed").unwrap();
        assert!(snapshot.require_unchanged().is_err());
        fs::write(&frozen, b"device").unwrap();
        fs::set_permissions(&frozen, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(snapshot.root().join("extra"), b"extra").unwrap();
        assert!(snapshot.require_unchanged().is_err());
    }

    #[test]
    fn unsafe_source_members_are_rejected_without_publication() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let target = source.join("features.toml");
        fs::remove_file(&target).unwrap();
        symlink(source.join("chips/s5l8942x.toml"), &target).unwrap();

        assert!(freeze_explicit(&source, &run).is_err());
        assert!(!run.join(DIRECTORY).exists());

        fs::remove_file(&target).unwrap();
        fs::hard_link(source.join("chips/s5l8942x.toml"), &target).unwrap();
        assert!(freeze_explicit(&source, &run).is_err());
        assert!(!run.join(DIRECTORY).exists());

        fs::remove_file(&target).unwrap();
        fs::write(&target, b"features").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(freeze_explicit(&source, &run).is_err());
        assert!(!run.join(DIRECTORY).exists());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_utf8_member_is_rejected() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        write_fixture_file(
            &source
                .join("devices")
                .join(std::ffi::OsString::from_vec(vec![0xff])),
            b"bad",
        )
        .unwrap();
        assert!(freeze_explicit(&source, &run).is_err());
    }

    #[test]
    fn release_archive_is_reverified_and_unpack_cache_is_ignored() {
        let temporary = private_directory();
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let bytes = archive();
        let digest = hex(&Sha256::digest(&bytes));
        let archive = temporary.path().join("board-data.tar.gz");
        fs::write(&archive, &bytes).unwrap();

        let snapshot = freeze_archive(&archive, bytes.len() as u64, &digest, &run).unwrap();
        assert_eq!(snapshot.receipt().file_count, 3);
        snapshot.require_unchanged().unwrap();
        fs::write(&archive, b"changed").unwrap();
        assert_eq!(
            snapshot.require_unchanged().unwrap_err().code,
            Code::Refused
        );
    }

    #[test]
    fn manifest_mode_link_and_inventory_are_authenticated() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = freeze_explicit(&source, &run).unwrap();
        let manifest = snapshot.root().join(MANIFEST);

        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(snapshot.require_unchanged().is_err());
        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o600)).unwrap();
        let linked = run.join("manifest-link");
        fs::hard_link(&manifest, &linked).unwrap();
        assert!(snapshot.require_unchanged().is_err());
    }

    #[test]
    fn frozen_member_metadata_and_directory_substitution_are_refused() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = freeze_explicit(&source, &run).unwrap();
        let frozen = snapshot.root().join("devices/p105/device.toml");

        fs::set_permissions(&frozen, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(snapshot.require_unchanged().is_err());
        fs::set_permissions(&frozen, fs::Permissions::from_mode(0o600)).unwrap();

        let link = run.join("device-link");
        fs::hard_link(&frozen, &link).unwrap();
        assert!(snapshot.require_unchanged().is_err());
        fs::remove_file(&link).unwrap();

        fs::remove_file(&frozen).unwrap();
        symlink(source.join("devices/p105/device.toml"), &frozen).unwrap();
        assert!(snapshot.require_unchanged().is_err());
        fs::remove_file(&frozen).unwrap();
        fs::copy(source.join("devices/p105/device.toml"), &frozen).unwrap();
        fs::set_permissions(&frozen, fs::Permissions::from_mode(0o600)).unwrap();

        fs::remove_dir_all(snapshot.root().join("platforms")).unwrap();
        symlink(source.join("platforms"), snapshot.root().join("platforms")).unwrap();
        assert!(snapshot.require_unchanged().is_err());
    }

    #[test]
    fn same_size_archive_mutation_is_detected() {
        let temporary = private_directory();
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let mut bytes = archive();
        let digest = hex(&Sha256::digest(&bytes));
        let archive = temporary.path().join("board-data.tar.gz");
        fs::write(&archive, &bytes).unwrap();
        let snapshot = freeze_archive(&archive, bytes.len() as u64, &digest, &run).unwrap();

        bytes[0] ^= 1;
        fs::write(&archive, bytes).unwrap();
        assert_eq!(
            snapshot.require_unchanged().unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn file_count_is_bounded_before_manifest_encoding() {
        let file = FileReceipt {
            path: "devices/p105/device.toml".into(),
            bytes: 0,
            sha256: "0".repeat(64),
        };
        let files = vec![file; MAX_FILES + 1];
        assert_eq!(
            receipt(
                SourceReceipt::Explicit {
                    inventory_sha256: "0".repeat(64),
                },
                &files,
            )
            .unwrap_err()
            .code,
            Code::TooLarge
        );
    }

    #[test]
    fn aggregate_byte_limit_stops_before_the_next_file_is_created() {
        let temporary = private_directory();
        let source = temporary.path().join("source");
        let destination = temporary.path().join("destination");
        fs::write(&source, b"x").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
        let mut budget = EntryBudget {
            bytes: MAX_TOTAL_BYTES,
            ..EntryBudget::default()
        };

        assert_eq!(
            copy_file(
                &source,
                &destination,
                Path::new("devices/p105/next"),
                &mut budget,
            )
            .unwrap_err()
            .code,
            Code::TooLarge
        );
        assert!(fs::symlink_metadata(destination).is_err());
    }

    #[test]
    fn entry_boundary_publishes_reopens_and_refuses_one_more() {
        let broad = private_directory();
        let broad_source = source(broad.path());
        let run = broad.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = freeze_explicit(&broad_source, &run).unwrap();
        let devices = snapshot.root().join("devices");
        let baseline = 9;
        for index in 0..(MAX_ENTRIES - baseline) {
            DirBuilder::new()
                .mode(0o700)
                .create(devices.join(format!("empty-{index:05}")))
                .unwrap();
        }
        snapshot.require_unchanged().unwrap();
        freeze_explicit(&broad_source, &run)
            .unwrap()
            .require_unchanged()
            .unwrap();
        DirBuilder::new()
            .mode(0o700)
            .create(devices.join("one-too-many"))
            .unwrap();
        assert_eq!(
            snapshot.require_unchanged().unwrap_err().code,
            Code::TooLarge
        );
    }

    #[test]
    fn deep_source_directories_are_bounded() {
        let deep = private_directory();
        let deep_source = source(deep.path());
        let mut directory = deep_source.join("devices");
        for _ in 0..MAX_DEPTH {
            directory.push("nested");
            DirBuilder::new().mode(0o755).create(&directory).unwrap();
        }
        let run = deep.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            freeze_explicit(&deep_source, &run).unwrap_err().code,
            Code::TooLarge
        );
    }

    #[test]
    fn rename_before_parent_sync_reopens_and_finishes_publication() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        *FAIL_PARENT_SYNC.lock().unwrap() = Some(run.clone());

        assert_eq!(freeze_explicit(&source, &run).unwrap_err().code, Code::Io);
        assert!(run.join(DIRECTORY).is_dir());
        let reopened = freeze_explicit(&source, &run).unwrap();
        reopened.require_unchanged().unwrap();
    }

    #[test]
    fn interrupted_publication_and_dangling_destination_fail_closed() {
        let temporary = private_directory();
        let source = source(temporary.path());
        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let stale = run.join(".board-data.new-123-0");
        fs::create_dir(&stale).unwrap();

        assert_eq!(
            freeze_explicit(&source, &run).unwrap_err().code,
            Code::Refused
        );
        assert!(!run.join(DIRECTORY).exists());
        fs::remove_dir(&stale).unwrap();

        symlink(run.join("missing"), run.join(DIRECTORY)).unwrap();
        assert_eq!(
            freeze_explicit(&source, &run).unwrap_err().code,
            Code::Refused
        );
    }
}
