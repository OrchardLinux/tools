//! Installed-system readiness over the trusted USB serial cable.
//!
//! The ordinary installer accepts `ORCHARD READY <boot id>`. Autonomous
//! launch also requires a versioned session-evidence frame emitted after the
//! distribution has validated its ready record, live shell, Wayland socket,
//! m1n1 chosen properties and local-storage mounts.
use base64::Engine;
use orchard_flow::Event;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// What an installed system writes once its distribution is ready.
pub const LINE: &[u8] = b"ORCHARD READY";
const READY_PREFIX: &str = "ORCHARD READY ";
const SESSION_PREFIX: &str = "ORCHARD SESSION READY 2 ";
const SESSION_KIND: &str = "orchard.session-ready.v2";
const MAX_SERIAL_LINE: usize = 16 << 10;
const MAX_BLS_ENTRY: usize = 512;
const MAX_BLS_ENTRY_PATH: usize = 512;
const MAX_KERNEL_COMMAND_LINE: usize = 1023;
const MAX_READY_RECORD: usize = 4096;
const MAX_WAYLAND_SOCKET: usize = 108;
const MAX_SESSION_PAYLOAD: usize = ((MAX_SERIAL_LINE - SESSION_PREFIX.len()) / 4) * 3;

const BLS_ENTRY: &str = "orchard,m1n1-bls-entry";
const MAP_RUNS: &str = "orchard,m1n1-sftl-map-runs";
const LINUX_BYTES: &str = "orchard,m1n1-linux-bytes";
const INITRD_BYTES: &str = "orchard,m1n1-initrd-bytes";
const DEVICETREE_BYTES: &str = "orchard,m1n1-devicetree-bytes";
const BLS_ENTRY_PATH: &str = "orchard,m1n1-bls-entry-path";
const KERNEL_COMMAND_LINE: &str = "orchard,m1n1-kernel-command-line";

/// How long the installer listens after the install: ORCHARD_READY_SECONDS,
/// else 180 (as long as the installer before it waited); 0: not at all.
pub fn listen() -> Duration {
    let seconds = std::env::var("ORCHARD_READY_SECONDS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());
    Duration::from_secs(seconds.unwrap_or(180).min(3600))
}

/// Whether bytes from the console contain the generic ready marker.
pub fn said(bytes: &[u8]) -> bool {
    bytes.windows(LINE.len()).any(|window| window == LINE)
}

/// Verified evidence from one installed boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qualification {
    pub boot_id: String,
    pub kernel_boot_id: String,
    pub ready_boot_id: String,
    pub ready_sha256: String,
    pub ready_size: u64,
    pub ready_raw_base64: String,
    pub shell_pid: u32,
    pub shell_uid: u32,
    pub wayland_socket: String,
    pub wayland_socket_uid: u32,
    pub bls_entry: String,
    pub sftl_map_runs: u32,
    pub linux_bytes: u64,
    pub initrd_bytes: u64,
    pub devicetree_bytes: u64,
    pub bls_entry_path: String,
    pub kernel_command_line: String,
    pub chosen: BTreeMap<String, String>,
    pub root_device: String,
    pub root_filesystem: String,
    pub root_filesystem_uuid: String,
    pub boot_device: String,
    pub boot_filesystem: String,
    pub boot_partuuid: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualificationClass {
    ProxyFallback,
    Identity,
    Evidence,
    BootIdentity,
    Storage,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualificationError {
    pub class: QualificationClass,
    pub message: String,
}

impl QualificationError {
    fn new(class: QualificationClass, message: impl Into<String>) -> QualificationError {
        QualificationError {
            class,
            message: message.into(),
        }
    }
}

impl fmt::Display for QualificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionEvidence {
    kind: String,
    schema: u32,
    kernel_boot_id: String,
    ready: ReadyEvidence,
    chosen: BTreeMap<String, String>,
    mounts: BTreeMap<String, MountEvidence>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyEvidence {
    path: String,
    boot_id: String,
    raw_base64: String,
    sha256: String,
    shell_pid: u32,
    shell_uid: u32,
    size: u64,
    wayland_socket: String,
    wayland_socket_uid: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MountEvidence {
    source: String,
    fstype: String,
    filesystem_uuid: Option<String>,
    partuuid: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyRecord {
    boot_id: String,
    shell_pid: u32,
    wayland_socket: String,
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn printable(value: &str) -> bool {
    !value.is_empty() && value.chars().all(bls_character)
}

fn bls_character(character: char) -> bool {
    character == ' '
        || character.is_ascii_graphic()
        || (!character.is_ascii() && character.is_alphanumeric())
}

fn valid_bls_path(value: &str) -> bool {
    let Some(relative) = value.strip_prefix("/loader/entries/") else {
        return false;
    };
    value.len() <= MAX_BLS_ENTRY_PATH
        && printable(value)
        && relative.len() > ".conf".len()
        && !relative.contains('/')
        && relative.ends_with(".conf")
}

fn valid_kernel_command_line(value: &str) -> bool {
    value.len() <= MAX_KERNEL_COMMAND_LINE && !value.contains('\0')
}

fn positive<T>(value: &str, name: &str) -> Result<T, QualificationError>
where
    T: std::str::FromStr + ToString + Default + PartialEq,
{
    let parsed = value.parse::<T>().map_err(|_| {
        QualificationError::new(
            QualificationClass::Evidence,
            format!("{name} is not a canonical positive decimal string"),
        )
    })?;
    if parsed == T::default() || parsed.to_string() != value {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            format!("{name} is not a canonical positive decimal string"),
        ));
    }
    Ok(parsed)
}

fn chosen<'a>(
    values: &'a BTreeMap<String, String>,
    name: &str,
) -> Result<&'a str, QualificationError> {
    values.get(name).map(String::as_str).ok_or_else(|| {
        QualificationError::new(
            QualificationClass::Evidence,
            format!("session evidence lacks chosen property {name}"),
        )
    })
}

/// Rebuilds a parsed JSON value with every object inserted in lexical key
/// order. This stays deterministic whether serde_json uses its default map
/// or the workspace enables its preserve_order feature.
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

fn exact_keys(value: &serde_json::Value, expected: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == expected.len() && expected.iter().all(|key| object.contains_key(*key))
    })
}

fn validate_session(
    encoded: &str,
    ready_line_boot_id: &str,
    ready_path: &str,
) -> Result<Qualification, QualificationError> {
    if encoded.is_empty() || encoded.len() > MAX_SERIAL_LINE - SESSION_PREFIX.len() {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence has an invalid encoded size",
        ));
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| {
            QualificationError::new(
                QualificationClass::Evidence,
                "session evidence is not unpadded base64url",
            )
        })?;
    if bytes.is_empty()
        || bytes.len() > MAX_SESSION_PAYLOAD
        || base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&bytes) != encoded
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence has an invalid size or encoding",
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        QualificationError::new(
            QualificationClass::Evidence,
            format!("session evidence is not JSON: {error}"),
        )
    })?;
    if serde_json::to_vec(&canonical(value.clone())).ok().as_deref() != Some(bytes.as_slice()) {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence JSON is not canonical",
        ));
    }
    if !exact_keys(
        &value,
        &["chosen", "kernel_boot_id", "kind", "mounts", "ready", "schema"],
    ) || !exact_keys(
        &value["ready"],
        &[
            "boot_id",
            "path",
            "raw_base64",
            "sha256",
            "shell_pid",
            "shell_uid",
            "size",
            "wayland_socket",
            "wayland_socket_uid",
        ],
    ) || !exact_keys(&value["mounts"], &["/", "/boot"])
        || !exact_keys(
            &value["mounts"]["/"],
            &["filesystem_uuid", "fstype", "source"],
        )
        || !exact_keys(
            &value["mounts"]["/boot"],
            &["fstype", "partuuid", "source"],
        )
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence has the wrong object shape",
        ));
    }
    let evidence: SessionEvidence = serde_json::from_value(value).map_err(|error| {
        QualificationError::new(
            QualificationClass::Evidence,
            format!("session evidence has the wrong fields: {error}"),
        )
    })?;
    if evidence.kind != SESSION_KIND || evidence.schema != 2 {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence has an unsupported kind or schema",
        ));
    }
    if !uuid(ready_line_boot_id)
        || !uuid(&evidence.kernel_boot_id)
        || !uuid(&evidence.ready.boot_id)
    {
        return Err(QualificationError::new(
            QualificationClass::BootIdentity,
            "session evidence has an invalid boot ID",
        ));
    }
    if evidence.kernel_boot_id != ready_line_boot_id || evidence.ready.boot_id != ready_line_boot_id
    {
        return Err(QualificationError::new(
            QualificationClass::BootIdentity,
            "the kernel, ready record and serial marker name different boots",
        ));
    }
    if evidence.ready.path != ready_path {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            format!(
                "session evidence names ready path {}, expected {ready_path}",
                evidence.ready.path
            ),
        ));
    }
    if !sha256(&evidence.ready.sha256) {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the ready record hash is not lowercase SHA-256",
        ));
    }
    let ready_raw = base64::engine::general_purpose::STANDARD
        .decode(&evidence.ready.raw_base64)
        .map_err(|_| {
            QualificationError::new(
                QualificationClass::Evidence,
                "the ready record is not canonical padded base64",
            )
        })?;
    if ready_raw.is_empty()
        || ready_raw.len() > MAX_READY_RECORD
        || evidence.ready.size != ready_raw.len() as u64
        || base64::engine::general_purpose::STANDARD.encode(&ready_raw)
            != evidence.ready.raw_base64
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the ready record size or base64 is invalid",
        ));
    }
    let ready_digest = format!("{:x}", Sha256::digest(&ready_raw));
    if ready_digest != evidence.ready.sha256 {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the ready record bytes do not match their SHA-256",
        ));
    }
    let ready_record: ReadyRecord = serde_json::from_slice(&ready_raw).map_err(|error| {
        QualificationError::new(
            QualificationClass::Evidence,
            format!("the ready record has the wrong fields: {error}"),
        )
    })?;
    if ready_record.boot_id != evidence.ready.boot_id
        || ready_record.shell_pid != evidence.ready.shell_pid
        || ready_record.wayland_socket != evidence.ready.wayland_socket
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the ready record bytes conflict with the session evidence",
        ));
    }
    let socket_prefix = format!("/run/user/{}/", evidence.ready.shell_uid);
    if evidence.ready.shell_pid <= 1
        || evidence.ready.shell_uid == 0
        || evidence.ready.wayland_socket_uid != evidence.ready.shell_uid
        || evidence.ready.wayland_socket.is_empty()
        || evidence.ready.wayland_socket.len() > MAX_WAYLAND_SOCKET
        || !evidence.ready.wayland_socket.starts_with(&socket_prefix)
        || evidence.ready.wayland_socket.contains("//")
        || evidence.ready.wayland_socket.contains("/./")
        || evidence.ready.wayland_socket.contains("/../")
        || evidence.ready.wayland_socket.ends_with('/')
        || evidence.ready.wayland_socket.ends_with("/.")
        || evidence.ready.wayland_socket.ends_with("/..")
        || evidence.ready.wayland_socket.chars().any(char::is_control)
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the ready shell and Wayland socket evidence is invalid",
        ));
    }
    let expected = [
        BLS_ENTRY,
        MAP_RUNS,
        LINUX_BYTES,
        INITRD_BYTES,
        DEVICETREE_BYTES,
        BLS_ENTRY_PATH,
        KERNEL_COMMAND_LINE,
    ];
    if evidence.chosen.len() != expected.len()
        || expected
            .iter()
            .any(|name| !evidence.chosen.contains_key(*name))
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence does not contain exactly the seven m1n1 chosen properties",
        ));
    }
    let bls_entry = chosen(&evidence.chosen, BLS_ENTRY)?.to_owned();
    if bls_entry.len() > MAX_BLS_ENTRY || !printable(&bls_entry) {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the m1n1 BLS entry is invalid",
        ));
    }
    let sftl_map_runs = positive(chosen(&evidence.chosen, MAP_RUNS)?, MAP_RUNS)?;
    let linux_bytes = positive(chosen(&evidence.chosen, LINUX_BYTES)?, LINUX_BYTES)?;
    let initrd_bytes = positive(chosen(&evidence.chosen, INITRD_BYTES)?, INITRD_BYTES)?;
    let devicetree_bytes = positive(
        chosen(&evidence.chosen, DEVICETREE_BYTES)?,
        DEVICETREE_BYTES,
    )?;
    let bls_entry_path = chosen(&evidence.chosen, BLS_ENTRY_PATH)?.to_owned();
    if !valid_bls_path(&bls_entry_path) {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the m1n1 BLS entry path is invalid",
        ));
    }
    let kernel_command_line = chosen(&evidence.chosen, KERNEL_COMMAND_LINE)?.to_owned();
    if !valid_kernel_command_line(&kernel_command_line) {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "the m1n1 kernel command line is invalid",
        ));
    }

    if evidence.mounts.len() != 2
        || !evidence.mounts.contains_key("/")
        || !evidence.mounts.contains_key("/boot")
    {
        return Err(QualificationError::new(
            QualificationClass::Storage,
            "session evidence does not contain exactly / and /boot mounts",
        ));
    }
    let root = &evidence.mounts["/"];
    let boot = &evidence.mounts["/boot"];
    let root_filesystem_uuid = root.filesystem_uuid.as_deref().unwrap_or("");
    if root.source != "/dev/applesftl0p3"
        || root.fstype != "ext4"
        || !uuid(root_filesystem_uuid)
        || root.partuuid.is_some()
    {
        return Err(QualificationError::new(
            QualificationClass::Storage,
            format!(
                "root is {} {} with an invalid observed UUID, expected /dev/applesftl0p3 ext4",
                root.source, root.fstype,
            ),
        ));
    }
    let boot_partuuid = boot.partuuid.as_deref().unwrap_or("");
    if boot.source != "/dev/applesftl0p4"
        || boot.fstype != "vfat"
        || !uuid(boot_partuuid)
        || boot.filesystem_uuid.is_some()
    {
        return Err(QualificationError::new(
            QualificationClass::Storage,
            format!(
                "/boot is {} {} with an invalid observed PARTUUID, expected /dev/applesftl0p4 vfat",
                boot.source, boot.fstype,
            ),
        ));
    }
    Ok(Qualification {
        boot_id: ready_line_boot_id.to_owned(),
        kernel_boot_id: evidence.kernel_boot_id,
        ready_boot_id: evidence.ready.boot_id,
        ready_sha256: evidence.ready.sha256,
        ready_size: evidence.ready.size,
        ready_raw_base64: evidence.ready.raw_base64,
        shell_pid: evidence.ready.shell_pid,
        shell_uid: evidence.ready.shell_uid,
        wayland_socket: evidence.ready.wayland_socket,
        wayland_socket_uid: evidence.ready.wayland_socket_uid,
        bls_entry,
        sftl_map_runs,
        linux_bytes,
        initrd_bytes,
        devicetree_bytes,
        bls_entry_path,
        kernel_command_line,
        chosen: evidence.chosen,
        root_device: root.source.clone(),
        root_filesystem: root.fstype.clone(),
        root_filesystem_uuid: root_filesystem_uuid.to_owned(),
        boot_device: boot.source.clone(),
        boot_filesystem: boot.fstype.clone(),
        boot_partuuid: boot_partuuid.to_owned(),
    })
}

#[derive(Default)]
struct QualificationFrames {
    pending: Vec<u8>,
    ready_boot_id: Option<String>,
}

impl QualificationFrames {
    fn reopen(&mut self) {
        self.pending.clear();
    }

    fn push(
        &mut self,
        bytes: &[u8],
        ready_path: &str,
    ) -> Result<Option<Qualification>, QualificationError> {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut raw: Vec<u8> = self.pending.drain(..=end).collect();
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            if raw.len() > MAX_SERIAL_LINE {
                return Err(QualificationError::new(
                    QualificationClass::Evidence,
                    "a serial evidence line exceeds 16 KiB",
                ));
            }
            let line = String::from_utf8_lossy(&raw);
            if let Some(boot_id) = line.strip_prefix(READY_PREFIX) {
                if !uuid(boot_id) {
                    return Err(QualificationError::new(
                        QualificationClass::BootIdentity,
                        "the serial ready marker has an invalid boot ID",
                    ));
                }
                if self
                    .ready_boot_id
                    .as_deref()
                    .is_some_and(|known| known != boot_id)
                {
                    return Err(QualificationError::new(
                        QualificationClass::BootIdentity,
                        "serial ready markers name different boots",
                    ));
                }
                self.ready_boot_id = Some(boot_id.to_owned());
                continue;
            }
            if let Some(encoded) = line.strip_prefix(SESSION_PREFIX) {
                let boot_id = self.ready_boot_id.as_deref().ok_or_else(|| {
                    QualificationError::new(
                        QualificationClass::BootIdentity,
                        "session evidence arrived before the installed-kernel ready marker",
                    )
                })?;
                return validate_session(encoded, boot_id, ready_path).map(Some);
            }
            if line.starts_with("ORCHARD SESSION READY ") {
                return Err(QualificationError::new(
                    QualificationClass::Evidence,
                    "the installed system emitted an unsupported session evidence version",
                ));
            }
        }
        if self.pending.len() > MAX_SERIAL_LINE {
            return Err(QualificationError::new(
                QualificationClass::Evidence,
                "an unterminated serial line exceeds 16 KiB",
            ));
        }
        Ok(None)
    }
}

/// The started system on USB: an installed Orchard Linux system for `board`,
/// the unit `unit` where it is known.
fn system(board: &str, unit: Option<&str>, location: Option<&str>) -> Option<orchard_usb::Device> {
    orchard_usb::list().ok()?.into_iter().find(|device| {
        device.mode == orchard_usb::Mode::Linux
            && device.system == Some(orchard_usb::System::Installed)
            && device
                .identity
                .board
                .as_deref()
                .is_some_and(|found| found.eq_ignore_ascii_case(board))
            && unit.is_none_or(|expected| device.identity.unit.as_deref() == Some(expected))
            && location.is_none_or(|expected| device.location == expected)
    })
}

/// Waits for one exact installed system to announce its generic ready marker.
pub fn wait(
    board: &str,
    unit: Option<&str>,
    location: Option<&str>,
    limit: Duration,
) -> Result<(), String> {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        let Some(device) = system(board, unit, location) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let Some(Some(port)) = orchard_usb::serial_ports(std::slice::from_ref(&device))
            .into_iter()
            .next()
        else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let mut tty = match orchard_remote::serial::Tty::open(&port) {
            Ok(tty) => tty,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let mut seen = Vec::new();
        while Instant::now() < until {
            use orchard_remote::serial::Wire;
            let step = (Instant::now() + Duration::from_secs(2)).min(until);
            match tty.receive(step) {
                Ok(bytes) => {
                    seen.extend_from_slice(&bytes);
                    if said(&seen) {
                        return Ok(());
                    }
                    let keep = seen.len().saturating_sub(LINE.len());
                    seen.drain(..keep);
                }
                Err(_) if Instant::now() >= step => {}
                Err(_) => break,
            }
        }
    }
    Err(format!(
        "the installed system did not report its ready record within {} s",
        limit.as_secs()
    ))
}

/// Waits for the exact installed identity to emit its ready marker followed
/// by the versioned qualification record.
pub fn wait_qualification(
    board: &str,
    unit: &str,
    location: &str,
    ready_path: &str,
    limit: Duration,
) -> Result<Qualification, QualificationError> {
    let until = Instant::now() + limit;
    let mut frames = QualificationFrames::default();
    while Instant::now() < until {
        let listed = orchard_usb::list().map_err(|error| {
            QualificationError::new(QualificationClass::Identity, error.to_string())
        })?;
        let Some(device) = listed
            .into_iter()
            .find(|device| device.location == location)
        else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        if device.mode == orchard_usb::Mode::M1n1 {
            return Err(QualificationError::new(
                QualificationClass::ProxyFallback,
                "m1n1 exposed its proxy while installed readiness was being observed",
            ));
        }
        let exact = device.mode == orchard_usb::Mode::Linux
            && device.system == Some(orchard_usb::System::Installed)
            && device
                .identity
                .board
                .as_deref()
                .is_some_and(|found| found.eq_ignore_ascii_case(board))
            && device.identity.unit.as_deref() == Some(unit);
        if !exact {
            return Err(QualificationError::new(
                QualificationClass::Identity,
                "the accepted installed Linux identity changed before readiness",
            ));
        }
        let Some(Some(port)) = orchard_usb::serial_ports(std::slice::from_ref(&device))
            .into_iter()
            .next()
        else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let mut tty = match orchard_remote::serial::Tty::open(&port) {
            Ok(tty) => tty,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        frames.reopen();
        while Instant::now() < until {
            use orchard_remote::serial::Wire;
            let step = (Instant::now() + Duration::from_secs(2)).min(until);
            match tty.receive(step) {
                Ok(bytes) => {
                    if let Some(qualified) = frames.push(&bytes, ready_path)? {
                        return Ok(qualified);
                    }
                }
                Err(_) if Instant::now() >= step => {}
                Err(_) => break,
            }
        }
    }
    Err(QualificationError::new(
        QualificationClass::Timeout,
        format!(
            "the installed system did not report session evidence within {} s",
            limit.as_secs()
        ),
    ))
}

/// Listens on the started system's serial console in the background and sends
/// `SystemReady` once the generic marker arrives.
pub fn watch(board: String, unit: Option<String>, events: Sender<Event>) {
    let listen = listen();
    if listen.is_zero() {
        return;
    }
    std::thread::spawn(move || {
        if wait(&board, unit.as_deref(), None, listen).is_ok() {
            eprintln!(
                "{} timing: the system says it is ready",
                crate::install::stamp()
            );
            let _ = events.send(Event::SystemReady);
        } else {
            eprintln!(
                "ready: the system didn't say it is ready within {} s",
                listen.as_secs()
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use serde_json::{json, Value};

    const BOOT: &str = "12345678-1234-4abc-8def-123456789abc";
    const READY_PATH: &str = "/run/omarchy-session/ready.json";
    const ROOT_UUID: &str = "22222222-2222-4222-8222-222222222222";
    const BOOT_PARTUUID: &str = "33333333-3333-4333-8333-333333333333";

    fn ready_raw() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "boot_id": BOOT,
            "shell_pid": 321,
            "wayland_socket": "/run/user/1000/wayland-1"
        }))
        .unwrap()
    }

    fn evidence() -> Value {
        let raw = ready_raw();
        json!({
            "chosen": {
                BLS_ENTRY: "omarchy-a",
                BLS_ENTRY_PATH: "/loader/entries/omarchy-a.conf",
                DEVICETREE_BYTES: "9876",
                INITRD_BYTES: "4567",
                KERNEL_COMMAND_LINE: "root=PARTUUID=11111111-1111-4111-8111-111111111111 rw",
                LINUX_BYTES: "12345678",
                MAP_RUNS: "42"
            },
            "kernel_boot_id": BOOT,
            "kind": SESSION_KIND,
            "mounts": {
                "/": {"filesystem_uuid": ROOT_UUID, "fstype": "ext4", "source": "/dev/applesftl0p3"},
                "/boot": {"fstype": "vfat", "partuuid": BOOT_PARTUUID, "source": "/dev/applesftl0p4"}
            },
            "ready": {
                "boot_id": BOOT,
                "path": READY_PATH,
                "raw_base64": STANDARD.encode(&raw),
                "sha256": format!("{:x}", Sha256::digest(&raw)),
                "shell_pid": 321,
                "shell_uid": 1000,
                "size": raw.len(),
                "wayland_socket": "/run/user/1000/wayland-1",
                "wayland_socket_uid": 1000
            },
            "schema": 2
        })
    }

    fn session(value: &Value) -> String {
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap());
        format!("{SESSION_PREFIX}{encoded}\r\n")
    }

    fn frames(value: &Value) -> Vec<u8> {
        format!("boot noise\r\n{READY_PREFIX}{BOOT}\r\n{}", session(value)).into_bytes()
    }

    #[test]
    fn the_generic_line_is_found_among_console_output() {
        assert!(said(b"\r\nomarchy login: ORCHARD READY 1a2b\r\n"));
        assert!(!said(b"ORCHARD READ"));
    }

    #[test]
    fn fragmented_session_evidence_is_bound_to_the_ready_boot() {
        let wire = frames(&evidence());
        let mut parser = QualificationFrames::default();
        let mut result = None;
        for part in wire.chunks(7) {
            result = parser.push(part, READY_PATH).unwrap().or(result);
        }
        let qualified = result.expect("qualification");
        assert_eq!(qualified.boot_id, BOOT);
        assert_eq!(qualified.bls_entry, "omarchy-a");
        assert_eq!(qualified.sftl_map_runs, 42);
        assert_eq!(
            (
                qualified.linux_bytes,
                qualified.initrd_bytes,
                qualified.devicetree_bytes
            ),
            (12_345_678, 4567, 9876)
        );
        assert_eq!(
            (
                qualified.shell_pid,
                qualified.shell_uid,
                qualified.wayland_socket_uid
            ),
            (321, 1000, 1000)
        );
        assert_eq!(qualified.wayland_socket, "/run/user/1000/wayland-1");
        assert_eq!(qualified.ready_size, ready_raw().len() as u64);
        assert_eq!(qualified.root_filesystem_uuid, ROOT_UUID);
        assert_eq!(qualified.boot_partuuid, BOOT_PARTUUID);
        assert_eq!(
            qualified.bls_entry_path,
            "/loader/entries/omarchy-a.conf"
        );
    }

    #[test]
    fn reopening_discards_only_the_incomplete_serial_line() {
        let mut parser = QualificationFrames::default();
        parser.push(b"partial", READY_PATH).unwrap();
        parser.reopen();
        assert!(parser
            .push(&frames(&evidence()), READY_PATH)
            .unwrap()
            .is_some());

        let mut parser = QualificationFrames::default();
        parser
            .push(
                format!("{READY_PREFIX}{BOOT}\r\npartial").as_bytes(),
                READY_PATH,
            )
            .unwrap();
        parser.reopen();
        assert!(parser
            .push(session(&evidence()).as_bytes(), READY_PATH)
            .unwrap()
            .is_some());
    }

    #[test]
    fn serial_line_limit_matches_the_producer() {
        let mut exact = vec![b'x'; MAX_SERIAL_LINE];
        exact.push(b'\n');
        assert!(QualificationFrames::default()
            .push(&exact, READY_PATH)
            .unwrap()
            .is_none());

        let mut oversized = vec![b'x'; MAX_SERIAL_LINE + 1];
        oversized.push(b'\n');
        let error = QualificationFrames::default()
            .push(&oversized, READY_PATH)
            .unwrap_err();
        assert_eq!(error.class, QualificationClass::Evidence);
        assert_eq!(error.message, "a serial evidence line exceeds 16 KiB");
    }

    #[test]
    fn oversized_incomplete_serial_line_is_refused() {
        let error = QualificationFrames::default()
            .push(&vec![b'x'; MAX_SERIAL_LINE + 1], READY_PATH)
            .unwrap_err();
        assert_eq!(error.class, QualificationClass::Evidence);
        assert_eq!(error.message, "an unterminated serial line exceeds 16 KiB");
    }

    #[test]
    fn legacy_ready_alone_is_not_launch_qualification() {
        let mut parser = QualificationFrames::default();
        assert!(parser
            .push(format!("{READY_PREFIX}{BOOT}\r\n").as_bytes(), READY_PATH)
            .unwrap()
            .is_none());
    }

    #[test]
    fn malformed_or_noncanonical_frames_are_refused() {
        let mut parser = QualificationFrames::default();
        parser
            .push(format!("{READY_PREFIX}{BOOT}\n").as_bytes(), READY_PATH)
            .unwrap();
        let error = parser
            .push(b"ORCHARD SESSION READY 2 not+url\n", READY_PATH)
            .unwrap_err();
        assert_eq!(error.class, QualificationClass::Evidence);

        let mut parser = QualificationFrames::default();
        parser
            .push(format!("{READY_PREFIX}{BOOT}\n").as_bytes(), READY_PATH)
            .unwrap();
        let pretty = serde_json::to_vec_pretty(&evidence()).unwrap();
        let line = format!("{SESSION_PREFIX}{}\n", URL_SAFE_NO_PAD.encode(pretty));
        assert_eq!(
            parser.push(line.as_bytes(), READY_PATH).unwrap_err().class,
            QualificationClass::Evidence
        );

        let canonical = String::from_utf8(serde_json::to_vec(&evidence()).unwrap()).unwrap();
        let chosen = serde_json::to_string(&evidence()["chosen"]).unwrap();
        let duplicate_top = canonical.replacen(
            "{\"chosen\":",
            &format!("{{\"chosen\":{chosen},\"chosen\":"),
            1,
        );
        let duplicate_nested = canonical.replacen(
            &format!("\"boot_id\":\"{BOOT}\""),
            &format!("\"boot_id\":\"{BOOT}\",\"boot_id\":\"{BOOT}\""),
            1,
        );
        for duplicate in [duplicate_top, duplicate_nested] {
            let line = format!(
                "{READY_PREFIX}{BOOT}\n{SESSION_PREFIX}{}\n",
                URL_SAFE_NO_PAD.encode(duplicate)
            );
            assert_eq!(
                QualificationFrames::default()
                    .push(line.as_bytes(), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Evidence
            );
        }

        let value = evidence();
        let reordered = format!(
            "{{\"schema\":{},\"ready\":{},\"mounts\":{},\"kind\":{},\"kernel_boot_id\":{},\"chosen\":{}}}",
            value["schema"],
            value["ready"],
            value["mounts"],
            value["kind"],
            value["kernel_boot_id"],
            value["chosen"]
        );
        let line = format!(
            "{READY_PREFIX}{BOOT}\n{SESSION_PREFIX}{}\n",
            URL_SAFE_NO_PAD.encode(reordered)
        );
        let mut parser = QualificationFrames::default();
        assert_eq!(
            parser.push(line.as_bytes(), READY_PATH).unwrap_err().class,
            QualificationClass::Evidence
        );
    }

    #[test]
    fn boot_ids_must_match_in_all_three_places() {
        let mut changed = evidence();
        changed["ready"]["boot_id"] = json!("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
        let mut parser = QualificationFrames::default();
        let error = parser.push(&frames(&changed), READY_PATH).unwrap_err();
        assert_eq!(error.class, QualificationClass::BootIdentity);
    }

    #[test]
    fn legacy_session_v1_is_not_p105_qualification() {
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&evidence()).unwrap());
        let wire = format!(
            "{READY_PREFIX}{BOOT}\nORCHARD SESSION READY 1 {encoded}\n"
        );
        let error = QualificationFrames::default()
            .push(wire.as_bytes(), READY_PATH)
            .unwrap_err();
        assert_eq!(error.class, QualificationClass::Evidence);
    }

    #[test]
    fn chosen_numbers_are_canonical_and_positive() {
        for invalid in ["0", "01", "-1", "x"] {
            let mut changed = evidence();
            changed["chosen"][MAP_RUNS] = json!(invalid);
            let mut parser = QualificationFrames::default();
            assert_eq!(
                parser
                    .push(&frames(&changed), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Evidence
            );
        }
    }

    #[test]
    fn local_storage_mounts_are_exact() {
        for (mount, field, value) in [
            ("/", "source", "/dev/applesftl0p2"),
            ("/", "fstype", "btrfs"),
            ("/boot", "source", "/dev/applesftl0p3"),
            ("/boot", "fstype", "ext4"),
        ] {
            let mut changed = evidence();
            changed["mounts"][mount][field] = json!(value);
            let mut parser = QualificationFrames::default();
            assert_eq!(
                parser
                    .push(&frames(&changed), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Storage
            );
        }
        for (mount, field, value) in [
            ("/", "filesystem_uuid", "A1B2C3D4"),
            ("/boot", "partuuid", "A1B2C3D4"),
        ] {
            let mut changed = evidence();
            changed["mounts"][mount][field] = json!(value);
            assert_eq!(
                QualificationFrames::default()
                    .push(&frames(&changed), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Storage
            );
        }

        let mut extra = evidence();
        extra["mounts"]["/"]["partuuid"] = json!(BOOT_PARTUUID);
        assert_eq!(
            QualificationFrames::default()
                .push(&frames(&extra), READY_PATH)
                .unwrap_err()
                .class,
            QualificationClass::Evidence
        );

        for (mount, field) in [("/", "partuuid"), ("/boot", "filesystem_uuid")] {
            let mut null_extra = evidence();
            null_extra["mounts"][mount][field] = Value::Null;
            assert_eq!(
                QualificationFrames::default()
                    .push(&frames(&null_extra), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Evidence
            );
        }
    }

    #[test]
    fn ready_process_socket_and_hash_are_required() {
        for (field, value) in [
            ("shell_pid", json!(0)),
            ("shell_uid", json!(0)),
            ("wayland_socket_uid", json!(1001)),
            ("wayland_socket", json!("")),
            ("sha256", json!("ABC")),
        ] {
            let mut changed = evidence();
            changed["ready"][field] = value;
            let mut parser = QualificationFrames::default();
            assert_eq!(
                parser
                    .push(&frames(&changed), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Evidence
            );
        }
    }

    #[test]
    fn ready_record_bytes_size_hash_and_fields_are_bound() {
        for field in ["raw_base64", "size", "sha256"] {
            let mut changed = evidence();
            changed["ready"][field] = match field {
                "raw_base64" => json!(STANDARD.encode(b"{}")),
                "size" => json!(1),
                _ => json!("a".repeat(64)),
            };
            assert_eq!(
                QualificationFrames::default()
                    .push(&frames(&changed), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Evidence
            );
        }

        let mut unpadded = evidence();
        unpadded["ready"]["raw_base64"] = json!(STANDARD.encode(ready_raw()).trim_end_matches('='));
        assert_eq!(
            QualificationFrames::default()
                .push(&frames(&unpadded), READY_PATH)
                .unwrap_err()
                .class,
            QualificationClass::Evidence
        );

        let changed_raw = serde_json::to_vec(&json!({
            "boot_id": BOOT,
            "shell_pid": 322,
            "wayland_socket": "/run/user/1000/wayland-1"
        }))
        .unwrap();
        let mut conflict = evidence();
        conflict["ready"]["raw_base64"] = json!(STANDARD.encode(&changed_raw));
        conflict["ready"]["size"] = json!(changed_raw.len());
        conflict["ready"]["sha256"] = json!(format!("{:x}", Sha256::digest(&changed_raw)));
        assert_eq!(
            QualificationFrames::default()
                .push(&frames(&conflict), READY_PATH)
                .unwrap_err()
                .class,
            QualificationClass::Evidence
        );

        let duplicate_raw = format!(
            "{{\"boot_id\":\"{BOOT}\",\"boot_id\":\"{BOOT}\",\"shell_pid\":321,\"wayland_socket\":\"/run/user/1000/wayland-1\"}}"
        )
        .into_bytes();
        let mut duplicate = evidence();
        duplicate["ready"]["raw_base64"] = json!(STANDARD.encode(&duplicate_raw));
        duplicate["ready"]["size"] = json!(duplicate_raw.len());
        duplicate["ready"]["sha256"] =
            json!(format!("{:x}", Sha256::digest(&duplicate_raw)));
        assert_eq!(
            QualificationFrames::default()
                .push(&frames(&duplicate), READY_PATH)
                .unwrap_err()
                .class,
            QualificationClass::Evidence
        );
    }

    #[test]
    fn selected_bls_path_and_kernel_command_line_are_bounded() {
        let command = format!("root=x\t{}", "x".repeat(MAX_KERNEL_COMMAND_LINE - 7));
        assert_eq!(command.len(), MAX_KERNEL_COMMAND_LINE);
        let mut exact = evidence();
        exact["chosen"][KERNEL_COMMAND_LINE] = json!(command);
        assert!(QualificationFrames::default()
            .push(&frames(&exact), READY_PATH)
            .unwrap()
            .is_some());

        for (name, value) in [
            (KERNEL_COMMAND_LINE, "x".repeat(MAX_KERNEL_COMMAND_LINE + 1)),
            (KERNEL_COMMAND_LINE, "root=x\0rw".into()),
            (BLS_ENTRY, "omarchy\u{200b}-a".into()),
            (BLS_ENTRY_PATH, "/loader/entries/sub/entry.conf".into()),
            (BLS_ENTRY_PATH, "/loader/entries/.conf".into()),
            (BLS_ENTRY_PATH, "/loader/entries/omarchy\u{2028}-a.conf".into()),
            (BLS_ENTRY_PATH, "x".repeat(MAX_BLS_ENTRY_PATH + 1)),
        ] {
            let mut changed = evidence();
            changed["chosen"][name] = json!(value);
            assert_eq!(
                QualificationFrames::default()
                    .push(&frames(&changed), READY_PATH)
                    .unwrap_err()
                    .class,
                QualificationClass::Evidence
            );
        }
    }
}
