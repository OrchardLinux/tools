//! Autonomous installed boot for the 32-bit iBSS route.
//!
//! This path gives iBoot a pinned m1n1 Mach-O carrying `autoboot=1`, then
//! observes the installed Linux identity and its ready record. It never opens
//! m1n1's host proxy.
use crate::exec::Executor;
use orchard_boards::catalog::Catalog;
use orchard_boards::data::loaders;
use orchard_cache::store::{self, Store};
use orchard_flow::{Device, LaunchReceipt};
use orchard_usb::{Mode, System};
use std::fmt;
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
    let artifact_sha256 = store::sha256(&bytes);
    if artifact_sha256 != file.sha256 {
        return Err(Failure::new(
            Class::Loader,
            "the pinned m1n1 artifact hash changed after verification",
        ));
    }
    let autoboot = orchard_formats::m1n1::autoboot_arm(&bytes)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let autoboot_macho_sha256 = store::sha256(&autoboot);
    let final_img3 = orchard_formats::m1n1::kernel_image_arm(&autoboot)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?;
    let final_img3_sha256 = store::sha256(&final_img3);
    Ok(Loader {
        release: record.release,
        revision: revision.to_owned(),
        source_key: published.key.clone(),
        artifact_sha256,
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
    let catalog = Catalog::open(
        &executor
            .data()
            .map_err(|error| Failure::new(Class::Route, error.to_string()))?,
    )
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
    let ready_path = executor
        .release_for(&device.board)
        .map_err(|error| Failure::new(Class::Loader, error.to_string()))?
        .ready
        .ok_or_else(|| {
            Failure::new(Class::Loader, "the installed release names no ready record")
        })?;
    let loader = loader(executor)?;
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
        shell_pid: qualified.shell_pid,
        shell_uid: qualified.shell_uid,
        wayland_socket: qualified.wayland_socket,
        wayland_socket_uid: qualified.wayland_socket_uid,
        bls_entry: qualified.bls_entry,
        sftl_map_runs: qualified.sftl_map_runs,
        linux_bytes: qualified.linux_bytes,
        initrd_bytes: qualified.initrd_bytes,
        devicetree_bytes: qualified.devicetree_bytes,
        chosen: qualified.chosen,
        root_device: qualified.root_device,
        root_filesystem: qualified.root_filesystem,
        boot_device: qualified.boot_device,
        boot_filesystem: qualified.boot_filesystem,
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
}
