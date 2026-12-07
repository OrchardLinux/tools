//! Private content-addressed inputs for the P105 native recovery recipe.
use super::native_materialization::{self, ContentReceipt, SourceReceipt};
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const OBJECTS: &str = "objects";
const BUFFER: usize = 128 << 10;
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// An owner-only store containing the exact private inputs named by the
/// public recipe. The store performs no discovery or network access.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    objects: PathBuf,
    contract: BTreeMap<String, ContentReceipt>,
}

impl Store {
    /// Opens or creates a canonical mode-0700 store below an existing private
    /// directory.
    pub fn open(root: &Path) -> Result<Store> {
        Self::open_with_contract(root, native_materialization::source_contract())
    }

    /// Opens a complete preprovisioned store without creating or changing
    /// any directory. Production resize runs use this after public release
    /// authentication so an incomplete private store remains untouched.
    pub fn open_existing(root: &Path) -> Result<Store> {
        Self::open_existing_with_contract(root, native_materialization::source_contract())
    }

    fn open_with_contract(
        root: &Path,
        contract: BTreeMap<String, ContentReceipt>,
    ) -> Result<Store> {
        validate_contract(&contract)?;
        if !root.is_absolute() {
            return Err(Error::new(
                Code::InvalidInput,
                "native source cache path is not absolute",
            ));
        }
        let parent = root
            .parent()
            .ok_or_else(|| Error::new(Code::InvalidInput, "native source cache has no parent"))?;
        require_private_directory(parent, "native source cache parent")?;
        ensure_private_directory(root, parent, "native source cache")?;
        let root = fs::canonicalize(root).context(root.display())?;
        require_private_directory(&root, "native source cache")?;
        let objects = root.join(OBJECTS);
        ensure_private_directory(&objects, &root, "native source object directory")?;
        let store = Store {
            root,
            objects,
            contract,
        };
        store.validate_layout(false)?;
        Ok(store)
    }

    fn open_existing_with_contract(
        root: &Path,
        contract: BTreeMap<String, ContentReceipt>,
    ) -> Result<Store> {
        validate_contract(&contract)?;
        if !root.is_absolute() {
            return Err(Error::new(
                Code::InvalidInput,
                "native source cache path is not absolute",
            ));
        }
        require_private_directory(root, "native source cache")?;
        let root = fs::canonicalize(root).context(root.display())?;
        require_utf8_path(&root, "canonical native source cache")?;
        require_private_directory(&root, "native source cache")?;
        let objects = root.join(OBJECTS);
        require_private_directory(&objects, "native source object directory")?;
        let store = Store {
            root,
            objects,
            contract,
        };
        store.validate_layout(true)?;
        Ok(store)
    }

    /// The canonical private root. Receipts always name children of this path.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Imports one caller-selected private source after checking its exact
    /// recipe role, byte count and digest. Existing content is reverified.
    pub fn import(&self, role: &str, source: &Path) -> Result<SourceReceipt> {
        let expected = self.contract.get(role).ok_or_else(|| {
            Error::new(
                Code::InvalidInput,
                format!("{role} is not a qualified native source role"),
            )
        })?;
        self.validate_layout(false)?;
        let destination = self.objects.join(&expected.sha256);
        match fs::symlink_metadata(&destination) {
            Ok(_) => return verify_file(&destination, expected, role),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(Error::from(error).context(destination.display())),
        }
        let source = open_private(source, expected.size, role)?;
        let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let temporary = self.objects.join(format!(
            ".new-{}-{}-{sequence}",
            expected.sha256,
            std::process::id()
        ));
        let result = (|| {
            let mut input = source;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)
                .context(temporary.display())?;
            let mut digest = Sha256::new();
            let mut total = 0u64;
            let mut buffer = [0u8; BUFFER];
            loop {
                let count = input
                    .read(&mut buffer)
                    .context("read private native source")?;
                if count == 0 {
                    break;
                }
                total = total
                    .checked_add(count as u64)
                    .ok_or_else(|| Error::new(Code::TooLarge, "native source size overflow"))?;
                if total > expected.size {
                    return Err(Error::new(
                        Code::Format,
                        format!("private native source {role} has another byte count"),
                    ));
                }
                digest.update(&buffer[..count]);
                output
                    .write_all(&buffer[..count])
                    .context(temporary.display())?;
            }
            let seen = hex_digest(digest.finalize().as_slice());
            if total != expected.size || seen != expected.sha256 {
                return Err(Error::new(
                    Code::Format,
                    format!("private native source {role} differs from its qualified receipt"),
                ));
            }
            output.sync_all().context(temporary.display())?;
            match fs::hard_link(&temporary, &destination) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(Error::from(error).context(destination.display())),
            }
            fs::remove_file(&temporary).context(temporary.display())?;
            sync_directory(&self.objects)?;
            verify_file(&destination, expected, role)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        let receipt = result?;
        self.validate_layout(false)?;
        Ok(receipt)
    }

    /// Revalidates the complete seven-object inventory and returns the exact
    /// paths handed to the transaction request.
    pub fn resolve(&self) -> Result<BTreeMap<String, SourceReceipt>> {
        self.validate_layout(true)?;
        self.contract
            .iter()
            .map(|(role, expected)| {
                let receipt = verify_file(&self.objects.join(&expected.sha256), expected, role)?;
                Ok((role.clone(), receipt))
            })
            .collect()
    }

    fn validate_layout(&self, complete: bool) -> Result<()> {
        require_private_directory(&self.root, "native source cache")?;
        require_private_directory(&self.objects, "native source object directory")?;
        let root_members = fs::read_dir(&self.root)
            .context(self.root.display())?
            .map(|entry| {
                entry
                    .context(self.root.display())?
                    .file_name()
                    .into_string()
                    .map_err(|_| {
                        Error::new(Code::Refused, "native source cache has a non-UTF-8 member")
                    })
            })
            .collect::<Result<Vec<_>>>()?;
        if root_members.len() != 1 || root_members[0] != OBJECTS {
            return Err(Error::new(
                Code::Refused,
                "native source cache root has another inventory",
            ));
        }
        let expected: BTreeSet<&str> = self
            .contract
            .values()
            .map(|receipt| receipt.sha256.as_str())
            .collect();
        let mut seen = BTreeSet::new();
        for entry in fs::read_dir(&self.objects).context(self.objects.display())? {
            let entry = entry.context(self.objects.display())?;
            let name = entry.file_name().into_string().map_err(|_| {
                Error::new(Code::Refused, "native source cache has a non-UTF-8 object")
            })?;
            if !expected.contains(name.as_str()) || !seen.insert(name) {
                return Err(Error::new(
                    Code::Refused,
                    "native source cache contains an unexpected object",
                ));
            }
        }
        if complete && seen.len() != expected.len() {
            return Err(Error::new(
                Code::NotFound,
                "native source cache is incomplete",
            ));
        }
        Ok(())
    }
}

fn validate_contract(contract: &BTreeMap<String, ContentReceipt>) -> Result<()> {
    if contract.is_empty()
        || contract.values().any(|receipt| {
            receipt.size == 0
                || receipt.sha256.len() != 64
                || receipt
                    .sha256
                    .bytes()
                    .any(|byte| !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
        })
        || contract
            .values()
            .map(|receipt| receipt.sha256.as_str())
            .collect::<BTreeSet<_>>()
            .len()
            != contract.len()
    {
        return Err(Error::new(
            Code::Format,
            "native source cache contract is invalid",
        ));
    }
    Ok(())
}

fn verify_file(path: &Path, expected: &ContentReceipt, role: &str) -> Result<SourceReceipt> {
    let mut file = open_private(path, expected.size, role)?;
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; BUFFER];
    loop {
        let count = file.read(&mut buffer).context(path.display())?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or_else(|| Error::new(Code::TooLarge, "native source size overflow"))?;
        if total > expected.size {
            return Err(Error::new(
                Code::Format,
                format!("private native source {role} has another byte count"),
            ));
        }
        digest.update(&buffer[..count]);
    }
    if total != expected.size || hex_digest(digest.finalize().as_slice()) != expected.sha256 {
        return Err(Error::new(
            Code::Format,
            format!("private native source {role} differs from its qualified receipt"),
        ));
    }
    Ok(SourceReceipt {
        path: path.to_owned(),
        size: total,
        sha256: expected.sha256.clone(),
    })
}

fn open_private(path: &Path, expected_size: u64, role: &str) -> Result<fs::File> {
    if !path.is_absolute() {
        return Err(Error::new(
            Code::InvalidInput,
            format!("private native source {role} path is not absolute"),
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    if !metadata.file_type().is_file()
        || metadata.uid() != effective_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o600
        || metadata.len() != expected_size
    {
        return Err(Error::new(
            Code::Refused,
            format!("private native source {role} has unsafe metadata"),
        ));
    }
    Ok(file)
}

fn ensure_private_directory(path: &Path, parent: &Path, name: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => require_private_directory(path, name),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            match DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {
                    sync_directory(parent)?;
                    require_private_directory(path, name)
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    require_private_directory(path, name)
                }
                Err(error) => Err(Error::from(error).context(path.display())),
            }
        }
        Err(error) => Err(Error::from(error).context(path.display())),
    }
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

fn require_utf8_path(path: &Path, name: &str) -> Result<()> {
    if path.to_str().is_none() {
        return Err(Error::new(
            Code::Refused,
            format!("{name} path is not UTF-8"),
        ));
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .context(path.display())
}

fn hex_digest(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn private_directory() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        directory
    }

    fn contract(values: &[(&str, &[u8])]) -> BTreeMap<String, ContentReceipt> {
        values
            .iter()
            .map(|(role, bytes)| {
                (
                    (*role).into(),
                    ContentReceipt {
                        size: bytes.len() as u64,
                        sha256: hex_digest(&Sha256::digest(bytes)),
                    },
                )
            })
            .collect()
    }

    fn source(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join(name);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    #[test]
    fn imports_and_resolves_an_exact_private_inventory() {
        let temporary = private_directory();
        let store = Store::open_with_contract(
            &temporary.path().join("cache"),
            contract(&[("one", b"first"), ("two", b"second")]),
        )
        .unwrap();
        let one = source(temporary.path(), "one", b"first");
        let two = source(temporary.path(), "two", b"second");
        assert!(store.resolve().is_err());
        store.import("one", &one).unwrap();
        store.import("one", &one).unwrap();
        store.import("two", &two).unwrap();
        let resolved = store.resolve().unwrap();
        assert_eq!(resolved.len(), 2);
        for (role, receipt) in resolved {
            assert_eq!(
                receipt.path.parent(),
                Some(store.objects.as_path()),
                "{role}"
            );
            let metadata = fs::symlink_metadata(receipt.path).unwrap();
            assert_eq!(metadata.mode() & 0o7777, 0o600);
            assert_eq!(metadata.nlink(), 1);
        }
    }

    #[test]
    fn changed_sources_and_unknown_roles_are_refused_before_publication() {
        let temporary = private_directory();
        let store = Store::open_with_contract(
            &temporary.path().join("cache"),
            contract(&[("one", b"first")]),
        )
        .unwrap();
        let changed = source(temporary.path(), "changed", b"other");
        assert!(store.import("one", &changed).is_err());
        assert!(store.import("unknown", &changed).is_err());
        assert_eq!(fs::read_dir(&store.objects).unwrap().count(), 0);
    }

    #[test]
    fn links_modes_tampering_and_extra_objects_are_refused() {
        let temporary = private_directory();
        let contract = contract(&[("one", b"first")]);
        let store =
            Store::open_with_contract(&temporary.path().join("cache"), contract.clone()).unwrap();
        let original = source(temporary.path(), "original", b"first");
        let linked = temporary.path().join("linked");
        symlink(&original, &linked).unwrap();
        assert!(store.import("one", &linked).is_err());
        fs::remove_file(&linked).unwrap();
        fs::hard_link(&original, &linked).unwrap();
        assert!(store.import("one", &linked).is_err());
        fs::remove_file(&linked).unwrap();
        fs::set_permissions(&original, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.import("one", &original).is_err());
        fs::set_permissions(&original, fs::Permissions::from_mode(0o600)).unwrap();
        store.import("one", &original).unwrap();
        let object = store.objects.join(&contract["one"].sha256);
        fs::write(&object, b"other").unwrap();
        assert!(store.resolve().is_err());
        fs::write(store.objects.join("extra"), b"x").unwrap();
        assert!(store.resolve().is_err());
    }

    #[test]
    fn interrupted_import_and_private_directory_changes_require_inspection() {
        let temporary = private_directory();
        let store = Store::open_with_contract(
            &temporary.path().join("cache"),
            contract(&[("one", b"first")]),
        )
        .unwrap();
        fs::write(store.objects.join(".new-interrupted"), b"first").unwrap();
        assert!(store.resolve().is_err());
        fs::remove_file(store.objects.join(".new-interrupted")).unwrap();
        fs::set_permissions(&store.objects, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(store.resolve().is_err());
    }

    #[test]
    fn existing_only_open_requires_a_complete_store_without_changing_it() {
        let temporary = private_directory();
        let root = temporary.path().join("cache");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let expected = contract(&[("one", b"first")]);

        assert!(Store::open_existing_with_contract(&root, expected.clone()).is_err());
        assert!(!root.join(OBJECTS).exists());

        let store = Store::open_with_contract(&root, expected.clone()).unwrap();
        let one = source(temporary.path(), "one", b"first");
        store.import("one", &one).unwrap();
        let reopened = Store::open_existing_with_contract(&root, expected).unwrap();
        assert_eq!(reopened.resolve().unwrap().len(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn existing_only_open_rejects_a_non_utf8_canonical_root() {
        let temporary = private_directory();
        let parent = temporary
            .path()
            .join(std::ffi::OsString::from_vec(vec![b'n', 0xff]));
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        let root = parent.join("cache");
        let expected = contract(&[("one", b"first")]);
        let store = Store::open_with_contract(&root, expected.clone()).unwrap();
        let one = source(temporary.path(), "one", b"first");
        store.import("one", &one).unwrap();

        let alias = temporary.path().join("alias");
        symlink(&parent, &alias).unwrap();
        let error = Store::open_existing_with_contract(&alias.join("cache"), expected).unwrap_err();
        assert_eq!(error.code, Code::Refused);
    }

    #[test]
    fn canonical_source_paths_must_be_utf8() {
        let path = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff]));
        assert_eq!(
            require_utf8_path(&path, "canonical native source cache")
                .unwrap_err()
                .code,
            Code::Refused
        );
    }

    #[test]
    fn production_contract_has_the_seven_frozen_roles() {
        let contract = native_materialization::source_contract();
        assert_eq!(
            contract.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "base_ramdisk",
                "devicetree_img3",
                "ibec_raw",
                "ibss_raw",
                "ios_kloader",
                "kernelcache_img3",
                "recovery_marker",
            ])
        );
        validate_contract(&contract).unwrap();
    }
}
