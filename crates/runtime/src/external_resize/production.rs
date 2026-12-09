//! Resolves one complete, target-bound P105 resize run before device entry.

use super::artifact::{self, Driver};
use super::journal::{
    self, BoardDataBinding, ReleaseBinding, RouteBinding, RunBinding, TargetBinding,
};
use super::native_provider::{self, Provider};
use super::native_route;
use super::native_sources;
use super::p105_linux_route;
use super::policy;
use super::run_discovery::RunLease;
use crate::exec::{Executor, ReleaseSnapshot};
use orchard_boards::catalog::{Board, Catalog, Resize};
use orchard_cache::{Code, Error, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const NATIVE_SOURCE_STORE_ENV: &str = "ORCHARD_P105_NATIVE_SOURCE_STORE";
const BOARD: &str = "p105";
const HARDWARE_MODEL: &str = "p105ap";
const PRODUCT: &str = "iPad2,5";
const IOS_BUILD: &str = "13G36";
const CAPACITY_BYTES: u64 = 64_000_000_000;
const DATA_TARGET_BYTES: u64 = 40 << 30;

/// The exact public and private host state prepared before device entry.
///
/// The caller keeps the [`RunLease`] which selected this state. This value
/// contains no device transport and cannot mutate a target.
pub struct PreparedContext {
    executor: Executor,
    board: Board,
    policy: Resize,
    release: ReleaseSnapshot,
    driver: Driver,
    provider: Provider,
    native: native_route::Prepared,
    linux: p105_linux_route::Prepared,
    binding: RunBinding,
}

/// Owned fields returned when the coordinator runner is ready to compose its
/// live backend. The run lease remains with the caller of [`prepare`].
pub struct PreparedParts {
    pub executor: Executor,
    pub board: Board,
    pub policy: Resize,
    pub release: ReleaseSnapshot,
    pub driver: Driver,
    pub provider: Provider,
    pub native: native_route::Prepared,
    pub linux: p105_linux_route::Prepared,
    pub binding: RunBinding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolutionEvidence {
    driver_index_sha256: String,
    driver_platform: String,
    provider_index_url: String,
    provider_index_bytes: u64,
    provider_index_sha256: String,
    provider_route: String,
    provider_platform: String,
}

impl ResolutionEvidence {
    fn from_resolved(driver: &Driver, provider: &Provider) -> Self {
        Self {
            driver_index_sha256: driver.index_sha256.clone(),
            driver_platform: driver.platform.clone(),
            provider_index_url: provider.index.url.clone(),
            provider_index_bytes: provider.index.bytes,
            provider_index_sha256: provider.index.sha256.clone(),
            provider_route: provider.route.clone(),
            provider_platform: provider.platform.clone(),
        }
    }
}

impl PreparedContext {
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    pub fn board(&self) -> &Board {
        &self.board
    }

    pub fn policy(&self) -> &Resize {
        &self.policy
    }

    pub fn release(&self) -> &ReleaseSnapshot {
        &self.release
    }

    pub fn driver(&self) -> &Driver {
        &self.driver
    }

    pub fn provider(&self) -> &Provider {
        &self.provider
    }

    pub fn native(&self) -> &native_route::Prepared {
        &self.native
    }

    pub fn linux(&self) -> &p105_linux_route::Prepared {
        &self.linux
    }

    pub fn binding(&self) -> &RunBinding {
        &self.binding
    }

    pub fn require_binding(&self, binding: &RunBinding) -> Result<()> {
        if binding != &self.binding {
            return Err(changed(
                "the resize phase differs from the prepared target and release",
            ));
        }
        Ok(())
    }

    pub fn into_parts(self) -> PreparedParts {
        PreparedParts {
            executor: self.executor,
            board: self.board,
            policy: self.policy,
            release: self.release,
            driver: self.driver,
            provider: self.provider,
            native: self.native,
            linux: self.linux,
            binding: self.binding,
        }
    }
}

/// Expected hardware identity for preflight. The live session must prove it
/// independently before the coordinator can submit a storage operation.
pub fn expected_target(ecid: &str) -> Result<TargetBinding> {
    let target = TargetBinding {
        board: BOARD.into(), hardware_model: HARDWARE_MODEL.into(), product: PRODUCT.into(),
        ios_build: IOS_BUILD.into(), ecid: ecid.into(), capacity_bytes: CAPACITY_BYTES,
    };
    validate_target(&target)?;
    Ok(target)
}

pub struct PublicInputs {
    pub release: ReleaseSnapshot,
    pub driver: Driver,
    pub provider: Provider,
    board: Board,
    board_data: BoardDataBinding,
    resize_policy: Resize,
    linux: p105_linux_route::PublicRoute,
}

/// Verify the distribution, board data, driver, provider and Linux recovery
/// together, without opening a device, reading credentials or creating keys.
pub fn preflight(executor: &Executor, directory: &Path, target: &TargetBinding) -> Result<PublicInputs> {
    validate_target(target)?;

    // The qualified target already fixes the architecture. Looking up P105
    // in the unfrozen catalog would first load the default release's board data.
    let release = executor.release_snapshot_arm()?;
    if release.release.board_data.is_none() {
        return Err(format_error(
            "the selected ARMv7 release does not pin its board data",
        ));
    }
    let snapshot = executor.freeze_board_data_for_release(&release, directory)?;
    let board_data = BoardDataBinding::from(snapshot.receipt());
    require_prepared_board_data(executor, &board_data)?;

    // This catalog owns the authenticated snapshot bytes. No later worker
    // reopens the mutable source or the run-local snapshot paths.
    let catalog = executor.catalog()?;
    let board = catalog.board(BOARD)?;
    let resize_policy = policy::resolve(&board)?;
    validate_board(&catalog, &board, &resize_policy)?;

    let driver = artifact::resolve_with_policy(&board, &resize_policy, executor)?;
    validate_driver_target(&driver, target)?;
    let provider = native_provider::resolve_with_policy(&board, &resize_policy, executor)?;
    validate_resolved_policy(&resize_policy, &driver, &provider)?;
    let linux = p105_linux_route::resolve_public(executor, target, &release_binding(&driver), &release.index)?;
    p105_linux_route::require_snapshot(&linux, &release)?;
    Ok(PublicInputs { release, driver, provider, board, board_data, resize_policy, linux })
}

/// Prepares immutable inputs while the caller retains the per-target lease.
pub fn prepare(executor: Executor, lease: &mut RunLease) -> Result<PreparedContext> {
    let selected_run_id = lease.run_id().to_owned();
    let selected_target = lease.target().clone();
    let PublicInputs { release, driver, provider, board, board_data, resize_policy, linux: public_linux } =
        preflight(&executor, lease.directory(), &selected_target)?;
    let source_store = source_store_from_environment()?;
    let (native, linux_binding) = public_before_private(
        || Ok(public_linux),
        |public_linux| {
            let sources = native_sources::Store::open_existing(&source_store)?;
            let native = native_route::prepare(
                &provider,
                &sources,
                lease.directory(),
                &selected_run_id,
                &selected_target,
            )?;
            let linux =
                p105_linux_route::bind_transaction(&public_linux, &selected_target, &native.keys)?;
            Ok((native, linux))
        },
    )?;

    let binding = RunBinding {
        run_id: selected_run_id.clone(),
        target: selected_target.clone(),
        board_data,
        release: release_binding(&driver),
        routes: RouteBinding {
            native: native.binding.clone(),
            linux: linux_binding,
        },
    };
    require_binding_selection(&binding, &selected_run_id, &selected_target)?;
    require_route_digests(&binding)?;
    let linux = p105_linux_route::prepare(&executor, &binding, &native.keys)?;
    // Finish durable run initialization before any backend can see the
    // prepared context. A failure earlier in preparation remains resumable.
    drop(super::entry::Store::open_or_create(lease.directory(), &binding)?);
    drop(super::mode_transition::Store::open_or_create(lease, &binding)?);
    drop(super::native_dispatch_ledger::Store::open_or_create(lease, &binding)?);

    require_selected_run(
        &selected_run_id,
        &selected_target,
        lease.run_id(),
        lease.target(),
    )?;
    require_release_snapshot(&release, &executor.release_snapshot_for(BOARD)?)?;
    require_prepared_board_data(&executor, &binding.board_data)?;

    Ok(PreparedContext {
        executor,
        board,
        policy: resize_policy,
        release,
        driver,
        provider,
        native,
        linux,
        binding,
    })
}

fn public_before_private<P, N>(
    public: impl FnOnce() -> Result<P>,
    private: impl FnOnce(P) -> Result<N>,
) -> Result<N> {
    let public = public()?;
    private(public)
}

fn source_store_from_environment() -> Result<PathBuf> {
    let value = std::env::var_os(NATIVE_SOURCE_STORE_ENV).ok_or_else(|| {
        Error::new(
            Code::NotFound,
            format!("{NATIVE_SOURCE_STORE_ENV} is not set"),
        )
        .hint("point it at the preprovisioned P105 native source store")
    })?;
    source_store_path(value)
}

fn source_store_path(value: OsString) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(format_error(format!(
            "{NATIVE_SOURCE_STORE_ENV} is not an absolute path"
        )));
    }
    if path.to_str().is_none() {
        return Err(format_error(format!(
            "{NATIVE_SOURCE_STORE_ENV} is not a UTF-8 path"
        )));
    }
    Ok(path)
}

fn validate_target(target: &TargetBinding) -> Result<()> {
    if target.board != BOARD
        || target.hardware_model != HARDWARE_MODEL
        || target.product != PRODUCT
        || target.ios_build != IOS_BUILD
        || target.capacity_bytes != CAPACITY_BYTES
        || canonical_ecid(&target.ecid).is_none()
    {
        return Err(format_error(
            "the run lease does not name the qualified P105 target",
        ));
    }
    Ok(())
}

fn validate_board(catalog: &Catalog, board: &Board, resize: &Resize) -> Result<()> {
    let chip = catalog.chip(board.chip)?;
    if board.name != BOARD
        || !board.products.iter().any(|product| product == PRODUCT)
        || board.chip != 0x8942
        || board.board != 0x0a
        || board.status != "supported"
        || board.platform.as_deref() != Some("apple-armv7")
        || board.dtb.as_deref() != Some("s5l8942x-p105")
        || board.entries.iter().all(|entry| entry != "kdfu")
        || chip.cpid != 0x8942
        || chip.soc != "s5l8942x"
        || chip.architecture != "arm"
        || chip.image_format != "img3"
        || !qualified_resize_policy(resize)
    {
        return Err(Error::new(
            Code::Unsupported,
            "the selected board lacks the qualified P105 resize routes",
        ));
    }
    Ok(())
}

fn qualified_resize_policy(resize: &Resize) -> bool {
    resize.filesystem == "hfs"
        && resize.tool == "resize-hfs"
        && resize.ticket_kind == "resize-hfs.recovery.v1"
        && resize.protocol == 1
        && resize.builds.iter().any(|build| build == IOS_BUILD)
        && resize.routes.as_ref().is_some_and(|routes| {
            routes.native == "p105-resize-native" && routes.linux == "p105-resize-linux"
        })
        && resize.driver_index.is_some()
        && resize.native_provider_index.is_some()
}

fn validate_driver_target(driver: &Driver, target: &TargetBinding) -> Result<()> {
    if driver.protocol != 1
        || driver.target.board != target.board
        || driver.target.hardware_model != target.hardware_model
        || driver.target.product != target.product
        || driver.target.ios_build != target.ios_build
        || driver.target.capacity_bytes != target.capacity_bytes
        || driver.target.data_target_bytes != DATA_TARGET_BYTES
    {
        return Err(changed("the resolved driver names another P105 target"));
    }
    Ok(())
}

fn validate_resolved_policy(policy: &Resize, driver: &Driver, provider: &Provider) -> Result<()> {
    validate_resolution_evidence(policy, &ResolutionEvidence::from_resolved(driver, provider))
}

fn validate_resolution_evidence(policy: &Resize, evidence: &ResolutionEvidence) -> Result<()> {
    let driver_index = policy
        .driver_index
        .as_ref()
        .ok_or_else(|| format_error("the effective resize policy has no driver index"))?;
    let provider_index = policy
        .native_provider_index
        .as_ref()
        .ok_or_else(|| format_error("the effective resize policy has no native provider index"))?;
    let routes = policy
        .routes
        .as_ref()
        .ok_or_else(|| format_error("the effective resize policy has no recovery routes"))?;
    let host = artifact::host_platform()?;
    if !qualified_resize_policy(policy)
        || evidence.driver_index_sha256 != driver_index.sha256
        || evidence.provider_index_url != provider_index.url
        || evidence.provider_index_bytes != provider_index.size
        || evidence.provider_index_sha256 != provider_index.sha256
        || evidence.provider_route != routes.native
        || evidence.driver_platform != host
        || evidence.provider_platform != host
    {
        return Err(changed(
            "the resolved driver or provider differs from the effective resize policy",
        ));
    }
    Ok(())
}

fn release_binding(driver: &Driver) -> ReleaseBinding {
    ReleaseBinding {
        index_sha256: driver.index_sha256.clone(),
        archive_sha256: driver.archive_sha256.clone(),
        manifest_sha256: driver.manifest_sha256.clone(),
        source_revision: driver.source_revision.clone(),
        driver_revision: driver.driver_revision.clone(),
        orchard_recovery_revision: driver.orchard_recovery_revision.clone(),
        storage_fence_sha256: driver.storage_fence_sha256.clone(),
    }
}

fn require_route_digests(binding: &RunBinding) -> Result<()> {
    if binding.routes.native.boot_payload_sha256 != journal::native_boot_payload_sha256(binding)?
        || binding.routes.linux.boot_payload_sha256 != journal::linux_boot_payload_sha256(binding)?
    {
        return Err(changed("a retained recovery route digest changed"));
    }
    Ok(())
}

fn require_prepared_board_data(executor: &Executor, expected: &BoardDataBinding) -> Result<()> {
    let actual = executor.frozen_board_data_receipt()?;
    if BoardDataBinding::from(&actual) != *expected {
        return Err(changed(
            "the prepared board data differs from the resize binding",
        ));
    }
    Ok(())
}

fn require_release_snapshot(expected: &ReleaseSnapshot, actual: &ReleaseSnapshot) -> Result<()> {
    if expected != actual {
        return Err(changed(
            "the retained P105 release snapshot changed during preparation",
        ));
    }
    Ok(())
}

fn require_selected_run(
    selected_run_id: &str,
    selected_target: &TargetBinding,
    current_run_id: &str,
    current_target: &TargetBinding,
) -> Result<()> {
    if selected_run_id != current_run_id || selected_target != current_target {
        return Err(changed(
            "the selected resize run or target changed during preparation",
        ));
    }
    Ok(())
}

fn require_binding_selection(
    binding: &RunBinding,
    selected_run_id: &str,
    selected_target: &TargetBinding,
) -> Result<()> {
    require_selected_run(
        selected_run_id,
        selected_target,
        &binding.run_id,
        &binding.target,
    )
}

fn canonical_ecid(value: &str) -> Option<u64> {
    let hex = value.strip_prefix("0x")?;
    let parsed = u64::from_str_radix(hex, 16).ok()?;
    (parsed != 0 && format!("0x{parsed:x}") == value).then_some(parsed)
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
    use orchard_boards::catalog::{ResizeDriverIndex, ResizeRoutes};
    use orchard_boards::release::{Platform, Receipt, Release};
    use sha2::{Digest, Sha256};
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::mpsc;

    const LOCAL_INDEX_ENV: &str = "ORCHARD_P105_LOCAL_RELEASE_INDEX";
    const LOCAL_INDEX_SHA256_ENV: &str = "ORCHARD_P105_LOCAL_RELEASE_INDEX_SHA256";

    fn target() -> TargetBinding {
        TargetBinding {
            board: BOARD.into(),
            hardware_model: HARDWARE_MODEL.into(),
            product: PRODUCT.into(),
            ios_build: IOS_BUILD.into(),
            ecid: "0xaaaabbbbccc".into(),
            capacity_bytes: CAPACITY_BYTES,
        }
    }

    fn content(name: &str, digit: char) -> Receipt {
        Receipt {
            url: format!("file:///fixture/{name}"),
            bytes: 1024,
            sha256: digit.to_string().repeat(64),
            expanded_bytes: None,
        }
    }

    fn release_snapshot() -> ReleaseSnapshot {
        ReleaseSnapshot {
            index: content("index.toml", '1'),
            selected: content("release.toml", '2'),
            release: Release {
                name: "Omarchy A".into(),
                version: "fixture".into(),
                account_user: None,
                account_pin: false,
                account: None,
                ready: Some("omarchy/ready.json".into()),
                cmdline: None,
                base: "pacman".into(),
                root: content("root.img", '3'),
                root_map: content("root.map", '4'),
                pongo: None,
                m1n1: Some(content("m1n1-armv7.macho", '5')),
                cascadia: Default::default(),
                install_tools: content("install-tools-armv7.tar.gz", '6'),
                logo: None,
                board_data: Some(content("board-data.tar.gz", '7')),
                platforms: vec![Platform {
                    name: "apple-armv7".into(),
                    boards: vec![BOARD.into()],
                    layer: content("platform.tar.gz", '8'),
                }],
            },
        }
    }

    fn policy() -> Resize {
        Resize {
            filesystem: "hfs".into(),
            tool: "resize-hfs".into(),
            ticket_kind: "resize-hfs.recovery.v1".into(),
            builds: vec![IOS_BUILD.into()],
            protocol: 1,
            routes: Some(ResizeRoutes {
                native: "p105-resize-native".into(),
                linux: "p105-resize-linux".into(),
            }),
            driver_index: Some(ResizeDriverIndex {
                url: "file:///fixture/driver-index.json".into(),
                size: 100,
                sha256: "a".repeat(64),
            }),
            native_provider_index: Some(ResizeDriverIndex {
                url: "file:///fixture/provider-index.json".into(),
                size: 200,
                sha256: "b".repeat(64),
            }),
        }
    }

    fn private_directory() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        directory
    }

    fn board_source(root: &Path) -> PathBuf {
        let source = root.join("source");
        fs::create_dir_all(source.join("devices/p105")).unwrap();
        fs::create_dir_all(source.join("chips")).unwrap();
        fs::create_dir_all(source.join("platforms")).unwrap();
        fs::write(source.join("devices/p105/device.toml"), b"device").unwrap();
        fs::write(source.join("chips/s5l8942x.toml"), b"chip").unwrap();
        fs::write(source.join("platforms/apple-armv7.toml"), b"platform").unwrap();
        source
    }

    #[test]
    fn source_store_path_is_absolute_and_utf8() {
        assert!(source_store_path(OsString::from("relative/store")).is_err());
        assert!(source_store_path(OsString::from_vec(vec![b'/', 0xff])).is_err());
        assert_eq!(
            source_store_path(OsString::from("/private/source-store")).unwrap(),
            Path::new("/private/source-store")
        );
    }

    #[test]
    fn cold_preflight_selects_armv7_before_opening_board_data() {
        use super::super::run_discovery::{RunPurpose, open_or_create};

        let temporary = private_directory();
        let arm_manifest = b"
schema = 2
kind = 'orchard.install'
name = 'Omarchy A'
version = 'fixture'
[root]
file = 'root.img'
bytes = 1
sha256 = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
[root.map]
file = 'root.map'
bytes = 1
sha256 = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
[install_tools]
file = 'tools.tar.gz'
bytes = 1
sha256 = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
[platforms]
";
        fs::write(temporary.path().join("arm.toml"), arm_manifest).unwrap();
        let index = format!(
            "schema = 2\nkind = 'orchard.index'\n\
             [release]\nfile = 'missing.toml'\nbytes = 1\nsha256 = '{:064}'\n\
             [releases.armv7]\nfile = 'arm.toml'\nbytes = {}\nsha256 = '{:x}'\n",
            0,
            arm_manifest.len(),
            Sha256::digest(arm_manifest),
        );
        let index_path = temporary.path().join("index.toml");
        fs::write(&index_path, index).unwrap();
        let (events, _) = mpsc::channel();
        let executor = Executor::new(None, &temporary.path().join("cache"), events)
            .with_local_release(&index_path)
            .unwrap();
        let mut lease =
            open_or_create(temporary.path(), &target(), RunPurpose::InstallAndQualify).unwrap();

        let error = prepare(executor, &mut lease).err().unwrap();
        assert_eq!(error.code, Code::Format, "{error}");
        assert_eq!(
            error.message,
            "the selected ARMv7 release does not pin its board data",
        );
        assert!(!lease.directory().join("board-data").exists());
    }

    #[test]
    fn public_resolution_precedes_private_materialization() {
        let events = RefCell::new(Vec::new());
        let private = public_before_private(
            || {
                events.borrow_mut().push("public");
                Ok(17_u8)
            },
            |public| {
                events.borrow_mut().push("private");
                Ok(u16::from(public) + 1)
            },
        )
        .unwrap();
        assert_eq!(private, 18);
        assert_eq!(*events.borrow(), ["public", "private"]);

        events.borrow_mut().clear();
        let error = public_before_private::<(), ()>(
            || {
                events.borrow_mut().push("public");
                Err(changed("public release changed"))
            },
            |_| {
                events.borrow_mut().push("private");
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.code, Code::DeviceChanged);
        assert_eq!(*events.borrow(), ["public"]);
    }

    #[test]
    fn unfrozen_and_mismatched_board_data_are_refused() {
        let temporary = private_directory();
        let source = board_source(temporary.path());
        let (events, _) = mpsc::channel();
        let executor = Executor::new(Some(&source), &temporary.path().join("cache"), events);
        let expected = BoardDataBinding {
            inventory_sha256: "1".repeat(64),
            file_count: 3,
            total_bytes: 19,
            source: journal::BoardDataSourceBinding::Explicit {
                inventory_sha256: "1".repeat(64),
            },
        };
        assert_eq!(
            require_prepared_board_data(&executor, &expected)
                .unwrap_err()
                .code,
            Code::NotFound
        );

        let run = temporary.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = executor.freeze_board_data(&run).unwrap();
        let actual = BoardDataBinding::from(snapshot.receipt());
        require_prepared_board_data(&executor, &actual).unwrap();
        assert_eq!(
            require_prepared_board_data(&executor, &expected)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn release_target_and_run_drift_are_refused() {
        let release = release_snapshot();
        require_release_snapshot(&release, &release).unwrap();
        let mut changed = release.clone();
        changed.selected.sha256 = "9".repeat(64);
        assert_eq!(
            require_release_snapshot(&release, &changed)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );

        let selected_target = target();
        let run_id = "123e4567-e89b-42d3-a456-426614174000";
        require_selected_run(run_id, &selected_target, run_id, &selected_target).unwrap();
        assert_eq!(
            require_selected_run(
                run_id,
                &selected_target,
                "123e4567-e89b-42d3-a456-426614174001",
                &selected_target,
            )
            .unwrap_err()
            .code,
            Code::DeviceChanged
        );
        let mut other_target = selected_target;
        other_target.ecid = "0xaaaabbbbccd".into();
        assert_eq!(
            require_selected_run(run_id, &other_target, run_id, &target())
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    #[test]
    fn exact_policy_and_target_shape_are_required() {
        let policy = policy();
        assert!(qualified_resize_policy(&policy));
        validate_target(&target()).unwrap();

        let mut changed = policy.clone();
        changed.routes.as_mut().unwrap().linux = "another-linux-route".into();
        assert!(!qualified_resize_policy(&changed));
        let mut changed_target = target();
        changed_target.ecid = "0x0aaaabbbbccc".into();
        assert!(validate_target(&changed_target).is_err());
    }

    #[test]
    fn swapped_driver_or_provider_policy_is_refused() {
        let policy = policy();
        let host = artifact::host_platform().unwrap();
        let evidence = ResolutionEvidence {
            driver_index_sha256: "a".repeat(64),
            driver_platform: host.clone(),
            provider_index_url: "file:///fixture/provider-index.json".into(),
            provider_index_bytes: 200,
            provider_index_sha256: "b".repeat(64),
            provider_route: "p105-resize-native".into(),
            provider_platform: host,
        };
        validate_resolution_evidence(&policy, &evidence).unwrap();

        let mut changed = evidence.clone();
        changed.driver_index_sha256 = "c".repeat(64);
        assert_eq!(
            validate_resolution_evidence(&policy, &changed)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
        let mut changed = evidence;
        changed.provider_route = "another-native-route".into();
        assert_eq!(
            validate_resolution_evidence(&policy, &changed)
                .unwrap_err()
                .code,
            Code::DeviceChanged
        );
    }

    /// Cross-repository qualification for a regenerated local Omarchy A
    /// release which contains the exact ARMv7 m1n1 and P105 platform records.
    #[test]
    #[ignore = "needs ORCHARD_P105_LOCAL_RELEASE_INDEX and its SHA-256"]
    fn regenerated_local_omarchy_release_is_exact() {
        let path = PathBuf::from(std::env::var_os(LOCAL_INDEX_ENV).unwrap());
        let expected = std::env::var(LOCAL_INDEX_SHA256_ENV).unwrap();
        assert!(path.is_absolute());
        assert!(expected.len() == 64 && expected.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let bytes = fs::read(&path).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), expected);

        let temporary = private_directory();
        let (events, _) = mpsc::channel();
        let executor = Executor::new(None, &temporary.path().join("cache"), events)
            .with_local_release(&path)
            .unwrap();
        let release = executor.release_snapshot_arm().unwrap();
        assert_eq!(release.release.name, "Omarchy A");
        assert!(release.release.platform_for(BOARD).is_some());
        assert!(release.release.m1n1.is_some());
        assert!(release.release.board_data.is_some());
    }

    /// Exercises the real provider and materializer without a device. Private
    /// Apple inputs remain outside the output and the test's temporary state.
    #[test]
    #[ignore = "needs pinned local indexes and ORCHARD_P105_NATIVE_SOURCE_STORE"]
    fn candidate_preparation_reopens_from_empty_state_without_a_device() {
        use super::super::run_discovery::{self, RunPurpose};
        let release = PathBuf::from(std::env::var_os(LOCAL_INDEX_ENV).unwrap());
        let expected = std::env::var(LOCAL_INDEX_SHA256_ENV).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(fs::read(&release).unwrap())), expected);
        let temporary = private_directory();
        let root = temporary.path().join("state");
        let cache = temporary.path().join("cache");
        let (events, _) = mpsc::channel();
        let mut lease = run_discovery::open_or_create(&root, &target(), RunPurpose::InstallAndQualify).unwrap();
        let executor = Executor::new(None, &cache, events).with_local_release(&release).unwrap();
        let first = prepare(executor, &mut lease).unwrap();
        let expected_binding = first.binding().clone();
        assert_eq!(first.linux().evidence().receipts.m1n1_revision, expected_binding.routes.linux.m1n1_revision);
        struct NoDevice;
        impl super::super::live::Operator for NoDevice {
            fn approve(&mut self, _: &super::super::coordinator::ApprovalRequest) -> Result<bool> { panic!("host preparation must not ask for a mutation") }
            fn reconnect_native_cable(&mut self) -> Result<()> { panic!("host preparation must not request a cable action") }
            fn confirm_blue_recovery(&mut self) -> Result<()> { panic!("host preparation must not request a boot") }
            fn authorize_boot(&mut self, _: journal::Operation) -> Result<()> { panic!("host preparation must not request a boot") }
        }
        let (backend, mut driver) = super::super::live::LiveBackend::new(
            &first, &mut lease, &std::env::current_exe().unwrap(), NoDevice,
        ).unwrap();
        assert_eq!(backend.request_context().run_id, expected_binding.run_id);
        use super::super::coordinator::DriverIo;
        assert_eq!(driver.prepare(first.driver(), &serde_json::json!({})).err().unwrap().code, Code::Refused);
        drop(driver);
        drop(backend);
        drop(first);
        drop(lease);
        let (events, _) = mpsc::channel();
        let mut lease = run_discovery::open_or_create(&root, &target(), RunPurpose::InstallAndQualify).unwrap();
        let executor = Executor::new(None, &cache, events).with_local_release(&release).unwrap();
        let resumed = prepare(executor, &mut lease).unwrap();
        assert_eq!(resumed.binding(), &expected_binding);
        assert!(!lease.journal_directory().exists());
    }
}
