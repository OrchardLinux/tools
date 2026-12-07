//! Explicit local qualification for an unpublished P105 resize policy.
//!
//! Released board data remains authoritative. Until it carries the two
//! publication receipts, a developer can name both local indexes and their
//! expected hashes. The index resolvers still verify every selected archive.

use orchard_boards::catalog::{Board, Resize, ResizeDriverIndex, ResizeRoutes};
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::path::Path;

const MAX_INDEX_BYTES: u64 = 1 << 20;
const DRIVER_PATH: &str = "ORCHARD_RESIZE_DRIVER_INDEX";
const DRIVER_SHA256: &str = "ORCHARD_RESIZE_DRIVER_INDEX_SHA256";
const PROVIDER_PATH: &str = "ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX";
const PROVIDER_SHA256: &str = "ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX_SHA256";

#[derive(Default)]
struct LocalPins {
    driver_path: Option<OsString>,
    driver_sha256: Option<String>,
    provider_path: Option<OsString>,
    provider_sha256: Option<String>,
}

impl LocalPins {
    fn environment() -> LocalPins {
        LocalPins {
            driver_path: std::env::var_os(DRIVER_PATH),
            driver_sha256: std::env::var(DRIVER_SHA256).ok(),
            provider_path: std::env::var_os(PROVIDER_PATH),
            provider_sha256: std::env::var(PROVIDER_SHA256).ok(),
        }
    }

    fn present(&self) -> usize {
        [
            self.driver_path.is_some(),
            self.driver_sha256.is_some(),
            self.provider_path.is_some(),
            self.provider_sha256.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count()
    }
}

/// Returns board data's policy, or the explicitly pinned local P105 policy
/// while its release receipts remain unpublished.
pub fn resolve(board: &Board) -> Result<Resize> {
    resolve_with(board, LocalPins::environment())
}

fn resolve_with(board: &Board, local: LocalPins) -> Result<Resize> {
    if let Some(policy) = &board.resize {
        if policy.driver_index.is_some() || policy.native_provider_index.is_some() {
            return Ok(policy.clone());
        }
        require_p105_policy(board, policy)?;
    } else {
        require_p105_board(board)?;
    }

    match local.present() {
        0 => {
            return Err(Error::new(
                Code::NotFound,
                format!("{} has no published external resize policy", board.name),
            )
            .hint(format!(
                "use board data with release receipts, or set {DRIVER_PATH}, {DRIVER_SHA256}, {PROVIDER_PATH}, and {PROVIDER_SHA256} for local qualification"
            )))
        }
        4 => {}
        _ => {
            return Err(Error::new(
                Code::InvalidInput,
                "local P105 resize qualification requires both index paths and both SHA-256 receipts",
            ))
        }
    }

    let driver_index = local_pin(
        Path::new(
            local
                .driver_path
                .as_ref()
                .expect("all local pins are present"),
        ),
        local
            .driver_sha256
            .as_deref()
            .expect("all local pins are present"),
        "resize driver index",
    )?;
    let native_provider_index = local_pin(
        Path::new(
            local
                .provider_path
                .as_ref()
                .expect("all local pins are present"),
        ),
        local
            .provider_sha256
            .as_deref()
            .expect("all local pins are present"),
        "native provider index",
    )?;

    Ok(Resize {
        filesystem: "hfs".into(),
        tool: "resize-hfs".into(),
        ticket_kind: "resize-hfs.recovery.v1".into(),
        builds: vec!["13G36".into()],
        protocol: 1,
        routes: Some(ResizeRoutes {
            native: "p105-resize-native".into(),
            linux: "p105-resize-linux".into(),
        }),
        driver_index: Some(driver_index),
        native_provider_index: Some(native_provider_index),
    })
}

fn require_p105_board(board: &Board) -> Result<()> {
    if board.name != "p105"
        || board.products != ["iPad2,5"]
        || board.chip != 0x8942
        || board.board != 0x0a
        || board.status != "supported"
        || board.platform.as_deref() != Some("apple-armv7")
        || board.dtb.as_deref() != Some("s5l8942x-p105")
        || !board.entries.iter().any(|entry| entry == "kdfu")
    {
        return Err(Error::new(
            Code::NotFound,
            format!("{} has no external resize policy", board.name),
        ));
    }
    Ok(())
}

fn require_p105_policy(board: &Board, policy: &Resize) -> Result<()> {
    require_p105_board(board)?;
    if policy.filesystem != "hfs"
        || policy.tool != "resize-hfs"
        || policy.ticket_kind != "resize-hfs.recovery.v1"
        || policy.builds != ["13G36"]
        || policy.protocol != 1
        || policy.routes
            != Some(ResizeRoutes {
                native: "p105-resize-native".into(),
                linux: "p105-resize-linux".into(),
            })
    {
        return Err(Error::new(
            Code::DeviceChanged,
            "local resize receipts do not match the board's P105 policy",
        ));
    }
    Ok(())
}

fn local_pin(path: &Path, expected: &str, what: &str) -> Result<ResizeDriverIndex> {
    if !path.is_absolute() {
        return Err(Error::new(
            Code::InvalidInput,
            format!("local {what} path is not absolute"),
        ));
    }
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::new(
            Code::InvalidInput,
            format!("local {what} SHA-256 is not 64 lowercase hex digits"),
        ));
    }
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(Error::new(
            Code::InvalidInput,
            format!("local {what} is not a regular file"),
        )
        .context(path.display()));
    }
    if metadata.len() == 0 || metadata.len() > MAX_INDEX_BYTES {
        return Err(Error::new(
            Code::TooLarge,
            format!("local {what} has an invalid byte count"),
        )
        .context(path.display()));
    }
    let canonical = fs::canonicalize(path).context(path.display())?;
    let bytes = fs::read(&canonical).context(canonical.display())?;
    if bytes.len() as u64 != metadata.len() {
        return Err(Error::new(
            Code::DeviceChanged,
            format!("local {what} changed while it was read"),
        )
        .context(canonical.display()));
    }
    let actual = hex(&Sha256::digest(&bytes));
    if actual != expected {
        return Err(Error::new(
            Code::Format,
            format!("local {what} SHA-256 is {actual}, expected {expected}"),
        )
        .context(canonical.display()));
    }
    let path = canonical.to_str().ok_or_else(|| {
        Error::new(
            Code::InvalidInput,
            format!("local {what} path is not UTF-8"),
        )
    })?;
    Ok(ResizeDriverIndex {
        url: format!("file://{path}"),
        size: bytes.len() as u64,
        sha256: expected.into(),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_boards::catalog::Catalog;
    use std::path::PathBuf;

    fn load_board(
        name: &str,
        product: &str,
        chip: u32,
        board: u32,
        resize: &str,
    ) -> (tempfile::TempDir, Board) {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("devices").join(name);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("device.toml"),
            format!(
                "schema = 1\n[device]\nname = \"Test\"\napple_products = [\"{product}\"]\n\
                 [match.dfu]\nchip = {chip}\nboard = {board}\n\
                 [boot]\nentries = [\"kdfu\"]\n\
                 [kernel]\nplatform = \"apple-armv7\"\ndtb = \"s5l8942x-p105\"\n\
                 [support]\nstatus = \"supported\"\n{resize}"
            ),
        )
        .unwrap();
        let loaded = Catalog::open(root.path()).unwrap().board(name).unwrap();
        (root, loaded)
    }

    fn p105(resize: &str) -> (tempfile::TempDir, Board) {
        load_board("p105", "iPad2,5", 0x8942, 0x0a, resize)
    }

    fn local(root: &Path) -> LocalPins {
        let driver = root.join("driver-index.json");
        let provider = root.join("provider-index.json");
        fs::write(&driver, b"driver").unwrap();
        fs::write(&provider, b"provider").unwrap();
        LocalPins {
            driver_path: Some(driver.into_os_string()),
            driver_sha256: Some(hex(&Sha256::digest(b"driver"))),
            provider_path: Some(provider.into_os_string()),
            provider_sha256: Some(hex(&Sha256::digest(b"provider"))),
        }
    }

    #[test]
    fn constructs_the_exact_local_p105_policy() {
        let (root, board) = p105("");
        let policy = resolve_with(&board, local(root.path())).unwrap();
        assert_eq!(policy.filesystem, "hfs");
        assert_eq!(policy.tool, "resize-hfs");
        assert_eq!(policy.ticket_kind, "resize-hfs.recovery.v1");
        assert_eq!(policy.builds, ["13G36"]);
        assert_eq!(policy.protocol, 1);
        assert_eq!(
            policy.routes,
            Some(ResizeRoutes {
                native: "p105-resize-native".into(),
                linux: "p105-resize-linux".into(),
            })
        );
        assert!(policy.driver_index.unwrap().url.starts_with("file:///"));
        assert!(policy
            .native_provider_index
            .unwrap()
            .url
            .starts_with("file:///"));
    }

    #[test]
    fn preserves_released_board_data_and_other_boards() {
        let published = "[resize]\nfilesystem = \"hfs\"\ntool = \"resize-hfs\"\n\
                         ticket_kind = \"resize-hfs.recovery.v1\"\nbuilds = [\"13G36\"]\n\
                         [resize.routes]\nnative = \"p105-resize-native\"\nlinux = \"p105-resize-linux\"\n\
                         [resize.driver_index]\nurl = \"https://example.test/driver\"\nbytes = 1\nsha256 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n\
                         [resize.native_provider_index]\nurl = \"https://example.test/provider\"\nbytes = 1\nsha256 = \"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\"\n";
        let (root, board) = p105(published);
        let expected = board.resize.clone().unwrap();
        assert_eq!(resolve_with(&board, local(root.path())).unwrap(), expected);

        let (root, other) = load_board("j71b", "iPad7,5", 0x8010, 0x18, "");
        let error = resolve_with(&other, local(root.path())).unwrap_err();
        assert_eq!(error.code, Code::NotFound);
    }

    #[test]
    fn refuses_partial_or_changed_local_receipts() {
        let (root, board) = p105("");
        let mut pins = local(root.path());
        pins.provider_sha256 = None;
        assert_eq!(
            resolve_with(&board, pins).unwrap_err().code,
            Code::InvalidInput
        );

        let pins = local(root.path());
        fs::write(root.path().join("driver-index.json"), b"changed").unwrap();
        assert_eq!(resolve_with(&board, pins).unwrap_err().code, Code::Format);

        let mut pins = local(root.path());
        pins.driver_path = Some(PathBuf::from("relative-index.json").into_os_string());
        assert_eq!(
            resolve_with(&board, pins).unwrap_err().code,
            Code::InvalidInput
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_local_index() {
        use std::os::unix::fs::symlink;

        let (root, board) = p105("");
        let mut pins = local(root.path());
        let linked = root.path().join("linked-index.json");
        symlink(root.path().join("driver-index.json"), &linked).unwrap();
        pins.driver_path = Some(linked.into_os_string());
        assert_eq!(
            resolve_with(&board, pins).unwrap_err().code,
            Code::InvalidInput
        );
    }

    #[test]
    fn requires_an_exact_declared_p105_base_policy() {
        let declared = "[resize]\nfilesystem = \"apfs\"\ntool = \"resize-apfs\"\n\
                        ticket_kind = \"resize-apfs.recovery.v1\"\nbuilds = [\"13G36\"]\n\
                        [resize.routes]\nnative = \"p105-resize-native\"\nlinux = \"p105-resize-linux\"\n";
        let (root, board) = p105(declared);
        assert_eq!(
            resolve_with(&board, local(root.path())).unwrap_err().code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn requires_the_qualified_p105_install_capabilities() {
        let (root, board) = p105("");
        let mut mismatches = Vec::new();

        let mut changed = board.clone();
        changed.status = "untested".into();
        mismatches.push(changed);

        let mut changed = board.clone();
        changed.platform = Some("apple-a7".into());
        mismatches.push(changed);

        let mut changed = board.clone();
        changed.dtb = Some("other".into());
        mismatches.push(changed);

        let mut changed = board;
        changed.entries.clear();
        mismatches.push(changed);

        for changed in mismatches {
            assert_eq!(
                resolve_with(&changed, local(root.path())).unwrap_err().code,
                Code::NotFound
            );
        }
    }

    /// Cross-repository qualification with the exact produced index files:
    /// ORCHARD_RESIZE_DRIVER_INDEX=/abs/index.json
    /// ORCHARD_RESIZE_DRIVER_INDEX_SHA256=<64 lowercase hex>
    /// ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX=/abs/index.json
    /// ORCHARD_RESIZE_NATIVE_PROVIDER_INDEX_SHA256=<64 lowercase hex>
    /// cargo test -p orchard-runtime released_indexes_fill_unpublished_policy
    /// -- --ignored --nocapture
    #[test]
    #[ignore = "needs the exact released local qualification indexes"]
    fn released_indexes_fill_unpublished_policy() {
        let (_root, board) = p105("");
        let policy = resolve(&board).unwrap();
        let driver = policy.driver_index.unwrap();
        let provider = policy.native_provider_index.unwrap();
        assert_eq!(
            driver.sha256,
            std::env::var(DRIVER_SHA256).expect(DRIVER_SHA256)
        );
        assert_eq!(
            provider.sha256,
            std::env::var(PROVIDER_SHA256).expect(PROVIDER_SHA256)
        );
        assert!(driver.url.starts_with("file:///"));
        assert!(provider.url.starts_with("file:///"));
        println!(
            "driver_index={} bytes={} native_provider_index={} bytes={}",
            driver.sha256, driver.size, provider.sha256, provider.size
        );
    }
}
