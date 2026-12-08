//! Autonomous installed boot for the 32-bit iBSS route.
//!
//! This path gives iBoot a pinned m1n1 Mach-O carrying `autoboot=1`, then
//! observes the installed Linux identity and its ready record. It never opens
//! m1n1's host proxy.
use crate::exec::Executor;
use crate::external_resize::journal::{ContentReceipt, LinuxRouteBinding};
use crate::release::Receipt;
use orchard_boards::data::loaders;
use orchard_boards::release;
use orchard_cache::store::{self, Store};
use orchard_flow::{Device, LaunchReceipt};
use orchard_usb::{Mode, System};
use std::fmt;
use std::fs;
use std::time::{Duration, Instant};

const LOADER_ASSET: &str = "m1n1-armv7.macho";

/// A stable failure class for a journal or command-line result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Route,
    Loader,
    Handoff,
    ProxyFallback,
    Identity,
    IdentityTimeout,
    ReadyOrder,
    Evidence,
    BootIdentity,
    Storage,
    ReadyTimeout,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Route => "route",
            Class::Loader => "loader",
            Class::Handoff => "handoff",
            Class::ProxyFallback => "proxy-fallback",
            Class::Identity => "identity",
            Class::IdentityTimeout => "identity-timeout",
            Class::ReadyOrder => "ready-before-identity",
            Class::Evidence => "evidence",
            Class::BootIdentity => "boot-identity",
            Class::Storage => "storage",
            Class::ReadyTimeout => "ready-timeout",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub class: Class,
    pub message: String,
}

impl Failure {
    fn new(class: Class, message: impl Into<String>) -> Failure {
        Failure {
            class,
            message: message.into(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "autonomous-launch/{}: {}",
            self.class.as_str(),
            self.message
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Identity,
    Ready { unit: String },
    Complete { unit: String },
}

/// The ordering boundary between USB identity and the Omarchy ready record.
#[derive(Debug, Clone)]
struct Machine {
    board: String,
    stage: Stage,
}

impl Machine {
    fn new(board: &str) -> Machine {
        Machine {
            board: board.to_owned(),
            stage: Stage::Identity,
        }
    }

    /// Returns true once the installed identity has been accepted. Other
    /// transient modes remain part of the bounded identity wait.
    fn observe_usb(&mut self, device: &orchard_usb::Device) -> Result<bool, Failure> {
        if !matches!(self.stage, Stage::Identity) {
            return Ok(true);
        }
        if device.mode == Mode::M1n1 {
            return Err(Failure::new(
                Class::ProxyFallback,
                "m1n1 exposed its proxy after the iBEC handoff",
            ));
        }
        if device.mode != Mode::Linux {
            return Ok(false);
        }
        if device.system != Some(System::Installed) {
            return Err(Failure::new(
                Class::Identity,
                format!(
                    "Linux announced {} instead of the installed system",
                    device.system.map_or("an unknown system", System::as_str)
                ),
            ));
        }
        let board = device.identity.board.as_deref().ok_or_else(|| {
            Failure::new(
                Class::Identity,
                "the installed Linux identity names no board",
            )
        })?;
        if !board.eq_ignore_ascii_case(&self.board) {
            return Err(Failure::new(
                Class::Identity,
                format!(
                    "installed Linux names board {board}, expected {}",
                    self.board
                ),
            ));
        }
        let unit = device.identity.unit.clone().ok_or_else(|| {
            Failure::new(
                Class::Identity,
                "the installed Linux identity names no unit",
            )
        })?;
        self.stage = Stage::Ready { unit };
        Ok(true)
    }

    fn observe_ready(&mut self) -> Result<(), Failure> {
        match &self.stage {
            Stage::Identity => Err(Failure::new(
                Class::ReadyOrder,
                "the ready record arrived before installed Linux identity",
            )),
            Stage::Ready { unit } => {
                self.stage = Stage::Complete { unit: unit.clone() };
                Ok(())
            }
            Stage::Complete { .. } => Ok(()),
        }
    }

    fn unit(&self) -> Option<&str> {
        match &self.stage {
            Stage::Ready { unit } | Stage::Complete { unit } => Some(unit),
            Stage::Identity => None,
        }
    }
}

fn identity_wait() -> Duration {
    let seconds = std::env::var("ORCHARD_LAUNCH_IDENTITY_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(120)
        .min(600);
    Duration::from_secs(seconds)
}

struct Loader {
    release: String,
    revision: String,
    source_key: String,
    artifact_sha256: String,
    autoboot_macho_sha256: String,
    final_img3_sha256: String,
    autoboot: Vec<u8>,
}

fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn git_revision(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn loader(executor: &Executor) -> Result<Loader, Failure> {
    let store = Store::open(Some(executor.cache()))
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let record =
        loaders::resolve(&store).map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let published = record
        .loaders
        .get("m1n1")
        .ok_or_else(|| Failure::new(Class::Loader, "the pinned build has no m1n1 component"))?;
    let file = published
        .files
        .iter()
        .find(|file| file.asset == LOADER_ASSET)
        .ok_or_else(|| {
            Failure::new(
                Class::Loader,
                format!("the pinned m1n1 source has no {LOADER_ASSET}"),
            )
        })?;
    let bytes = loaders::file(&store, &record, "m1n1", LOADER_ASSET)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let revision = published.revision.as_deref().ok_or_else(|| {
        Failure::new(
            Class::Loader,
            "the pinned m1n1 source has no full upstream revision",
        )
    })?;
    if !git_revision(revision) || !sha256(&published.key) || !sha256(&file.sha256) {
        return Err(Failure::new(
            Class::Loader,
            "the pinned m1n1 revision, source key, or artifact digest is invalid",
        ));
    }
    if store::sha256(&bytes) != file.sha256 {
        return Err(Failure::new(
            Class::Loader,
            "the pinned m1n1 artifact hash changed after verification",
        ));
    }
    pack_loader(
        record.release,
        revision,
        &published.key,
        &file.sha256,
        &bytes,
    )
}

fn retained_loader(executor: &Executor, retained: &LinuxRouteBinding) -> Result<Loader, Failure> {
    if retained.name != "p105-resize-linux"
        || retained.orchard_repository != "OrchardLinux/orchard"
        || !git_revision(&retained.orchard_revision)
        || !git_revision(&retained.m1n1_revision)
        || !sha256(&retained.m1n1_source_key)
    {
        return Err(Failure::new(
            Class::Loader,
            "the retained Linux route has invalid m1n1 provenance",
        ));
    }
    let bytes = retained_bytes(executor, &retained.m1n1, "m1n1")?;
    pack_loader(
        format!("retained:{}", retained.orchard_revision),
        &retained.m1n1_revision,
        &retained.m1n1_source_key,
        &retained.m1n1.sha256,
        &bytes,
    )
}

fn retained_bytes(
    executor: &Executor,
    receipt: &ContentReceipt,
    name: &str,
) -> Result<Vec<u8>, Failure> {
    if receipt.url.is_empty() || receipt.bytes == 0 || !sha256(&receipt.sha256) {
        return Err(Failure::new(
            Class::Loader,
            format!("the retained Linux route has an invalid {name} content receipt"),
        ));
    }
    let path = executor
        .download(&Receipt {
            url: receipt.url.clone(),
            bytes: receipt.bytes,
            sha256: receipt.sha256.clone(),
            expanded_bytes: None,
        })
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let bytes = fs::read(&path)
        .map_err(|error| Failure::new(Class::Loader, format!("{}: {error}", path.display())))?;
    if bytes.len() as u64 != receipt.bytes || store::sha256(&bytes) != receipt.sha256 {
        return Err(Failure::new(
            Class::Loader,
            format!("the retained {name} artifact changed while it was read"),
        ));
    }
    Ok(bytes)
}

fn retained_ready_path(
    executor: &Executor,
    retained: &LinuxRouteBinding,
) -> Result<String, Failure> {
    let bytes = retained_bytes(executor, &retained.release, "release")?;
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        Failure::new(
            Class::Loader,
            "the retained ARM release manifest is not UTF-8",
        )
    })?;
    let released = release::parse_release(text, release::base_of(&retained.release.url))
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let m1n1 = released.m1n1.ok_or_else(|| {
        Failure::new(
            Class::Loader,
            "the retained ARM release manifest names no m1n1 loader",
        )
    })?;
    if m1n1.url != retained.m1n1.url
        || m1n1.bytes != retained.m1n1.bytes
        || m1n1.sha256 != retained.m1n1.sha256
    {
        return Err(Failure::new(
            Class::Loader,
            "the retained ARM release selects another m1n1 loader",
        ));
    }
    released.ready.ok_or_else(|| {
        Failure::new(
            Class::Loader,
            "the retained ARM release names no ready record",
        )
    })
}

fn pack_loader(
    release: impl Into<String>,
    revision: &str,
    source_key: &str,
    expected_artifact_sha256: &str,
    bytes: &[u8],
) -> Result<Loader, Failure> {
    if !git_revision(revision)
        || !sha256(source_key)
        || !sha256(expected_artifact_sha256)
        || store::sha256(bytes) != expected_artifact_sha256
    {
        return Err(Failure::new(
            Class::Loader,
            "the retained m1n1 revision, source key, or artifact digest is invalid",
        ));
    }
    let autoboot = orchard_formats::m1n1::autoboot_arm(bytes)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let autoboot_macho_sha256 = store::sha256(&autoboot);
    let final_img3 = orchard_formats::m1n1::kernel_image_arm(&autoboot)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let final_img3_sha256 = store::sha256(&final_img3);
    Ok(Loader {
        release: release.into(),
        revision: revision.to_owned(),
        source_key: source_key.to_owned(),
        artifact_sha256: expected_artifact_sha256.to_owned(),
        autoboot_macho_sha256,
        final_img3_sha256,
        autoboot,
    })
}

fn wait_for_identity(
    location: &str,
    machine: &mut Machine,
) -> Result<orchard_usb::Device, Failure> {
    let until = Instant::now() + identity_wait();
    let mut last = None;
    while Instant::now() < until {
        let devices = orchard_usb::list()
            .map_err(|error| Failure::new(Class::Identity, error.to_string()))?;
        if let Some(device) = devices
            .into_iter()
            .find(|device| device.location == location)
        {
            last = Some(device.mode);
            if machine.observe_usb(&device)? {
                return Ok(device);
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let detail = last.map_or_else(
        || "nothing appeared at the device's USB port".to_owned(),
        |mode| format!("the last USB mode was {}", mode.as_str()),
    );
    Err(Failure::new(
        Class::IdentityTimeout,
        format!("installed Linux did not identify itself in time; {detail}"),
    ))
}

/// Starts the installed default entry without opening BootManager, then waits
/// for the exact installed identity and the release's ready record.
pub fn launch(executor: &Executor, device: &Device) -> Result<LaunchReceipt, Failure> {
    let loader = if executor.has_release_index() {
        release_loader(executor, &device.board)?
    } else {
        loader(executor)?
    };
    let ready_path = executor
        .release_for(&device.board)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?
        .ready
        .ok_or_else(|| {
            Failure::new(Class::Loader, "the installed release names no ready record")
        })?;
    launch_with_loader(executor, device, loader, ready_path)
}

fn release_loader(executor: &Executor, board: &str) -> Result<Loader, Failure> {
    let result = (|| -> orchard_cache::Result<Loader> {
        let release = executor.release_for(board)?;
        let artifact = release.m1n1.as_ref().ok_or_else(|| orchard_cache::Error::new(
            orchard_cache::Code::Format, "the release has no autonomous ARMv7 loader"))?;
        let read = |receipt: &orchard_boards::release::Receipt, limit: u64| -> orchard_cache::Result<Vec<u8>> {
            if receipt.bytes == 0 || receipt.bytes > limit {
                return Err(orchard_cache::Error::new(orchard_cache::Code::TooLarge, "release loader input exceeds its bound"));
            }
            let bytes = std::fs::read(executor.download(receipt)?)?;
            if bytes.len() as u64 != receipt.bytes || store::sha256(&bytes) != receipt.sha256 {
                return Err(orchard_cache::Error::new(orchard_cache::Code::DeviceChanged, "release loader input changed"));
            }
            Ok(bytes)
        };
        let tools = read(&release.install_tools, 64 << 20)?;
        let (_, source) = orchard_boards::install_env::p105_resize_tools(&tools)?;
        let layer = release.platform_for(board).ok_or_else(|| orchard_cache::Error::new(
            orchard_cache::Code::Format, "the release does not cover the launch board"))?;
        if source.schema != 1 || !git_revision(&source.orchard_revision)
            || source.layers.get(&layer.name) != Some(&layer.layer.sha256)
        {
            return Err(orchard_cache::Error::new(orchard_cache::Code::DeviceChanged, "release platform provenance does not match"));
        }
        let bytes = read(artifact, 64 << 20)?;
        pack_loader(format!("release:{}", release.version), &source.m1n1.revision,
            &source.m1n1.key, &source.m1n1.sha256, &bytes)
            .map_err(|e| orchard_cache::Error::new(orchard_cache::Code::Format, e.to_string()))
    })();
    result.map_err(|e| Failure::new(Class::Loader, e.to_string()))
}

/// Starts the installed system with the exact m1n1 receipt retained by the
/// completed resize and install journal. Mutable release selection is outside
/// this guarded path.
pub fn launch_retained(
    executor: &Executor,
    device: &Device,
    retained: &LinuxRouteBinding,
) -> Result<LaunchReceipt, Failure> {
    let loader = retained_loader(executor, retained)?;
    let ready_path = retained_ready_path(executor, retained)?;
    launch_with_loader(executor, device, loader, ready_path)
}

fn launch_with_loader(
    executor: &Executor,
    device: &Device,
    loader: Loader,
    ready_path: String,
) -> Result<LaunchReceipt, Failure> {
    let route = executor
        .boot_route(&device.board)
        .map_err(|error| Failure::new(Class::Route, error.to_string()))?;
    if route.name != "ibss" {
        return Err(Failure::new(
            Class::Route,
            format!(
                "{} uses the {} route, which has no qualified autonomous launch",
                device.board, route.name
            ),
        ));
    }
    let catalog = executor
        .catalog()
        .map_err(|error| Failure::new(Class::Route, error.to_string()))?;
    let board = catalog
        .board(&device.board)
        .map_err(|error| Failure::new(Class::Route, error.to_string()))?;
    let chip = catalog
        .chip(board.chip)
        .map_err(|error| Failure::new(Class::Route, error.to_string()))?;
    if chip.architecture != "arm" || chip.image_format != "img3" {
        return Err(Failure::new(
            Class::Route,
            "the loader-only ARM launch requires an IMG3 board",
        ));
    }
    eprintln!(
        "autonomous-launch: m1n1 release={} revision={} source_key={} artifact_sha256={} autoboot_macho_sha256={} final_img3_sha256={}",
        loader.release,
        loader.revision,
        loader.source_key,
        loader.artifact_sha256,
        loader.autoboot_macho_sha256,
        loader.final_img3_sha256
    );

    let mut session = crate::chain::session(device)
        .map_err(|error| Failure::new(Class::Handoff, error.to_string()))?;
    let location = session.device().location.clone();
    let image = loader.autoboot.clone();
    crate::ibss::start(executor, &mut session, &device.board, None, move |_| {
        Ok(image)
    })
    .map_err(|error| Failure::new(Class::Handoff, error.to_string()))?;

    let mut machine = Machine::new(&device.board);
    let installed = wait_for_identity(&location, &mut machine)?;
    let unit = machine
        .unit()
        .expect("accepted identity has a unit")
        .to_owned();
    let qualified = crate::ready::wait_qualification(
        &device.board,
        &unit,
        &installed.location,
        &ready_path,
        crate::ready::listen(),
    )
    .map_err(|error| {
        use crate::ready::QualificationClass as Ready;
        let class = match error.class {
            Ready::ProxyFallback => Class::ProxyFallback,
            Ready::Identity => Class::Identity,
            Ready::Evidence => Class::Evidence,
            Ready::BootIdentity => Class::BootIdentity,
            Ready::Storage => Class::Storage,
            Ready::Timeout => Class::ReadyTimeout,
        };
        Failure::new(class, error.message)
    })?;
    machine.observe_ready()?;

    Ok(LaunchReceipt {
        board: device.board.clone(),
        unit,
        installed_location: installed.location,
        installed_product: installed.product,
        ready_path,
        boot_id: qualified.boot_id,
        kernel_boot_id: qualified.kernel_boot_id,
        ready_boot_id: qualified.ready_boot_id,
        ready_sha256: qualified.ready_sha256,
        ready_size: qualified.ready_size,
        ready_raw_base64: qualified.ready_raw_base64,
        shell_pid: qualified.shell_pid,
        shell_uid: qualified.shell_uid,
        wayland_socket: qualified.wayland_socket,
        wayland_socket_uid: qualified.wayland_socket_uid,
        bls_entry: qualified.bls_entry,
        sftl_map_runs: qualified.sftl_map_runs,
        linux_bytes: qualified.linux_bytes,
        initrd_bytes: qualified.initrd_bytes,
        devicetree_bytes: qualified.devicetree_bytes,
        bls_entry_path: qualified.bls_entry_path,
        kernel_command_line: qualified.kernel_command_line,
        chosen: qualified.chosen,
        root_device: qualified.root_device,
        root_filesystem: qualified.root_filesystem,
        root_filesystem_uuid: qualified.root_filesystem_uuid,
        boot_device: qualified.boot_device,
        boot_filesystem: qualified.boot_filesystem,
        boot_partuuid: qualified.boot_partuuid,
        loader_release: loader.release,
        m1n1_revision: loader.revision,
        m1n1_source_key: loader.source_key,
        m1n1_artifact_sha256: loader.artifact_sha256,
        autoboot_macho_sha256: loader.autoboot_macho_sha256,
        final_img3_sha256: loader.final_img3_sha256,
        proxy_opened: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_resize::journal::MemberReceipt;
    use std::sync::mpsc;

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

    fn content(url: &str, bytes: &[u8]) -> ContentReceipt {
        ContentReceipt {
            url: url.into(),
            bytes: bytes.len() as u64,
            sha256: store::sha256(bytes),
        }
    }

    fn receipt_toml(receipt: &ContentReceipt) -> String {
        format!(
            "url = {:?}\nbytes = {}\nsha256 = {:?}\n",
            receipt.url, receipt.bytes, receipt.sha256
        )
    }

    fn member(path: &str) -> MemberReceipt {
        MemberReceipt {
            path: path.into(),
            bytes: 1,
            mode: 0o644,
            sha256: "b".repeat(64),
        }
    }

    fn retained(m1n1: ContentReceipt) -> LinuxRouteBinding {
        LinuxRouteBinding {
            name: "p105-resize-linux".into(),
            orchard_repository: "OrchardLinux/orchard".into(),
            orchard_revision: "1".repeat(40),
            index: ContentReceipt {
                url: "index".into(),
                bytes: 1,
                sha256: "a".repeat(64),
            },
            release: ContentReceipt {
                url: "release".into(),
                bytes: 1,
                sha256: "a".repeat(64),
            },
            platform_layer: ContentReceipt {
                url: "layer".into(),
                bytes: 1,
                sha256: "a".repeat(64),
            },
            install_tools: ContentReceipt {
                url: "tools".into(),
                bytes: 1,
                sha256: "a".repeat(64),
            },
            m1n1,
            m1n1_revision: "2".repeat(40),
            m1n1_source_key: "c".repeat(64),
            devicetree: member("boot/p105.dtb"),
            storage_fence: member("install/storage-fence"),
            authorized_keys: member("install/authorized_keys"),
            authorized_key_blob_sha256: "d".repeat(64),
            boot_payload_sha256: "e".repeat(64),
        }
    }

    fn usb(
        mode: Mode,
        system: Option<System>,
        board: Option<&str>,
        unit: Option<&str>,
    ) -> orchard_usb::Device {
        orchard_usb::Device {
            mode,
            system,
            location: "port-1".into(),
            product: None,
            identity: orchard_usb::Identity {
                board: board.map(str::to_owned),
                unit: unit.map(str::to_owned),
                ..Default::default()
            },
        }
    }

    #[test]
    fn m1n1_after_handoff_is_a_proxy_fallback_failure() {
        let error = Machine::new("p105")
            .observe_usb(&usb(Mode::M1n1, None, None, None))
            .unwrap_err();
        assert_eq!(error.class, Class::ProxyFallback);
    }

    #[test]
    fn installed_identity_must_precede_readiness() {
        let mut machine = Machine::new("p105");
        assert_eq!(
            machine.observe_ready().unwrap_err().class,
            Class::ReadyOrder
        );
        assert!(machine
            .observe_usb(&usb(
                Mode::Linux,
                Some(System::Installed),
                Some("P105"),
                Some("001122aabbcc"),
            ))
            .unwrap());
        machine.observe_ready().unwrap();
        assert_eq!(
            machine.stage,
            Stage::Complete {
                unit: "001122aabbcc".into()
            }
        );
    }

    #[test]
    fn another_linux_identity_cannot_satisfy_the_wait() {
        let mut machine = Machine::new("p105");
        let recovery = usb(
            Mode::Linux,
            Some(System::Recovery),
            Some("p105"),
            Some("001122aabbcc"),
        );
        assert_eq!(
            machine.observe_usb(&recovery).unwrap_err().class,
            Class::Identity
        );
        let other = usb(
            Mode::Linux,
            Some(System::Installed),
            Some("j71b"),
            Some("001122aabbcc"),
        );
        assert_eq!(
            machine.observe_usb(&other).unwrap_err().class,
            Class::Identity
        );
    }

    #[test]
    fn recorded_source_keys_and_hashes_are_lowercase_sha256() {
        assert!(git_revision(&"1".repeat(40)));
        assert!(!git_revision(&"A".repeat(40)));
        assert!(!git_revision(&"1".repeat(39)));
        assert!(sha256(&"a".repeat(64)));
        assert!(!sha256(&"A".repeat(64)));
        assert!(!sha256(&"a".repeat(63)));
    }

    #[test]
    fn guarded_loader_reads_only_the_retained_content_receipt() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("retained.macho");
        let bytes = macho_arm();
        fs::write(&path, &bytes).unwrap();
        let (events, _) = mpsc::channel();
        let executor = Executor::new(None, &root.path().join("cache"), events);
        let route = retained(content(&format!("file://{}", path.display()), &bytes));

        let loaded = retained_loader(&executor, &route).unwrap();
        assert_eq!(loaded.revision, route.m1n1_revision);
        assert_eq!(loaded.source_key, route.m1n1_source_key);
        assert_eq!(loaded.artifact_sha256, route.m1n1.sha256);
        assert_eq!(
            loaded.release,
            format!("retained:{}", route.orchard_revision)
        );
    }

    #[test]
    fn guarded_loader_rejects_artifact_or_provenance_drift() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("retained.macho");
        let bytes = macho_arm();
        fs::write(&path, &bytes).unwrap();
        let route = retained(content(&format!("file://{}", path.display()), &bytes));

        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() = 1;
        fs::write(&path, changed).unwrap();
        let (events, _) = mpsc::channel();
        let executor = Executor::new(None, &root.path().join("cache"), events);
        let Err(error) = retained_loader(&executor, &route) else {
            panic!("changed retained loader must be rejected")
        };
        assert_eq!(error.class, Class::Loader);

        let mut provenance = route;
        provenance.m1n1_source_key = "C".repeat(64);
        let Err(error) = retained_loader(&executor, &provenance) else {
            panic!("changed retained provenance must be rejected")
        };
        assert_eq!(error.class, Class::Loader);
    }

    #[test]
    fn guarded_ready_path_uses_the_retained_release_and_rejects_drift() {
        let root = tempfile::tempdir().unwrap();
        let m1n1_path = root.path().join("retained.macho");
        let m1n1_bytes = macho_arm();
        fs::write(&m1n1_path, &m1n1_bytes).unwrap();
        let m1n1 = content(&format!("file://{}", m1n1_path.display()), &m1n1_bytes);
        let release_path = root.path().join("release.toml");
        let release_text = format!(
            "schema = 2\nkind = \"orchard.install\"\nname = \"Omarchy A\"\nversion = \"test\"\n\
             [install]\nready = \"/run/omarchy-session/ready.json\"\n\
             [root]\n{}[root.map]\n{}[m1n1]\n{}[install_tools]\n{}\
             [platforms.armv7]\nboards = [\"p105\"]\n[platforms.armv7.layer]\n{}",
            receipt_toml(&m1n1),
            receipt_toml(&m1n1),
            receipt_toml(&m1n1),
            receipt_toml(&m1n1),
            receipt_toml(&m1n1),
        );
        fs::write(&release_path, release_text.as_bytes()).unwrap();
        let mut route = retained(m1n1);
        route.release = content(
            &format!("file://{}", release_path.display()),
            release_text.as_bytes(),
        );
        let (events, _) = mpsc::channel();
        let executor = Executor::new(None, &root.path().join("cache-a"), events);
        assert_eq!(
            retained_ready_path(&executor, &route).unwrap(),
            "/run/omarchy-session/ready.json"
        );

        fs::write(&release_path, release_text.replace("Omarchy A", "Changed")).unwrap();
        let (events, _) = mpsc::channel();
        let executor = Executor::new(None, &root.path().join("cache-b"), events);
        let error = retained_ready_path(&executor, &route).unwrap_err();
        assert_eq!(error.class, Class::Loader);
    }
}
    #[test]
    #[ignore = "needs ORCHARD_P105_LOCAL_RELEASE_INDEX"]
    fn pinned_release_prepares_an_autonomous_loader_without_usb() {
        let index = std::path::PathBuf::from(std::env::var_os("ORCHARD_P105_LOCAL_RELEASE_INDEX").unwrap());
        let temp = tempfile::tempdir().unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let executor = Executor::new(None, temp.path(), events).with_local_release(&index).unwrap();
        let loaded = release_loader(&executor, "p105").unwrap();
        let release = executor.release_for("p105").unwrap();
        assert_eq!(loaded.artifact_sha256, release.m1n1.unwrap().sha256);
        assert!(!loaded.autoboot.is_empty());
        assert_ne!(loaded.autoboot_macho_sha256, loaded.artifact_sha256);
    }
