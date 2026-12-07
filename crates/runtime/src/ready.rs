//! Installed-system readiness over the trusted USB serial cable.
//!
//! The ordinary installer accepts `ORCHARD READY <boot id>`. Autonomous
//! launch also requires a versioned session-evidence frame emitted after the
//! distribution has validated its ready record, live shell, Wayland socket,
//! m1n1 chosen properties and local-storage mounts.
use base64::Engine;
use orchard_flow::Event;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// What an installed system writes once its distribution is ready.
pub const LINE: &[u8] = b"ORCHARD READY";
const READY_PREFIX: &str = "ORCHARD READY ";
const SESSION_PREFIX: &str = "ORCHARD SESSION READY 1 ";
const SESSION_KIND: &str = "orchard.session-ready.v1";
const MAX_SESSION_PAYLOAD: usize = 16 << 10;
const MAX_SERIAL_LINE: usize = 16 << 10;
const MAX_BLS_ENTRY: usize = 512;

const BLS_ENTRY: &str = "orchard,m1n1-bls-entry";
const MAP_RUNS: &str = "orchard,m1n1-sftl-map-runs";
const LINUX_BYTES: &str = "orchard,m1n1-linux-bytes";
const INITRD_BYTES: &str = "orchard,m1n1-initrd-bytes";
const DEVICETREE_BYTES: &str = "orchard,m1n1-devicetree-bytes";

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
    pub shell_pid: u32,
    pub shell_uid: u32,
    pub wayland_socket: String,
    pub wayland_socket_uid: u32,
    pub bls_entry: String,
    pub sftl_map_runs: u32,
    pub linux_bytes: u64,
    pub initrd_bytes: u64,
    pub devicetree_bytes: u64,
    pub chosen: BTreeMap<String, String>,
    pub root_device: String,
    pub root_filesystem: String,
    pub boot_device: String,
    pub boot_filesystem: String,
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
    sha256: String,
    shell_pid: u32,
    shell_uid: u32,
    wayland_socket: String,
    wayland_socket_uid: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MountEvidence {
    source: String,
    fstype: String,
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

fn validate_session(
    encoded: &str,
    ready_line_boot_id: &str,
    ready_path: &str,
) -> Result<Qualification, QualificationError> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| {
            QualificationError::new(
                QualificationClass::Evidence,
                "session evidence is not unpadded base64url",
            )
        })?;
    if bytes.is_empty() || bytes.len() > MAX_SESSION_PAYLOAD {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence has an invalid size",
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
    let evidence: SessionEvidence = serde_json::from_value(value).map_err(|error| {
        QualificationError::new(
            QualificationClass::Evidence,
            format!("session evidence has the wrong fields: {error}"),
        )
    })?;
    if evidence.kind != SESSION_KIND || evidence.schema != 1 {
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
    if evidence.ready.shell_pid == 0
        || evidence.ready.shell_uid == 0
        || evidence.ready.wayland_socket_uid != evidence.ready.shell_uid
        || evidence.ready.wayland_socket.is_empty()
        || evidence.ready.wayland_socket.len() > 4096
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
    ];
    if evidence.chosen.len() != expected.len()
        || expected
            .iter()
            .any(|name| !evidence.chosen.contains_key(*name))
    {
        return Err(QualificationError::new(
            QualificationClass::Evidence,
            "session evidence does not contain exactly the five m1n1 chosen properties",
        ));
    }
    let bls_entry = chosen(&evidence.chosen, BLS_ENTRY)?.to_owned();
    if bls_entry.is_empty()
        || bls_entry.len() > MAX_BLS_ENTRY
        || bls_entry.chars().any(char::is_control)
    {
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
    if root.source != "/dev/applesftl0p3" || root.fstype != "ext4" {
        return Err(QualificationError::new(
            QualificationClass::Storage,
            format!(
                "root is {} {}, expected /dev/applesftl0p3 ext4",
                root.source, root.fstype
            ),
        ));
    }
    if boot.source != "/dev/applesftl0p4" || boot.fstype != "vfat" {
        return Err(QualificationError::new(
            QualificationClass::Storage,
            format!(
                "/boot is {} {}, expected /dev/applesftl0p4 vfat",
                boot.source, boot.fstype
            ),
        ));
    }
    Ok(Qualification {
        boot_id: ready_line_boot_id.to_owned(),
        kernel_boot_id: evidence.kernel_boot_id,
        ready_boot_id: evidence.ready.boot_id,
        ready_sha256: evidence.ready.sha256,
        shell_pid: evidence.ready.shell_pid,
        shell_uid: evidence.ready.shell_uid,
        wayland_socket: evidence.ready.wayland_socket,
        wayland_socket_uid: evidence.ready.wayland_socket_uid,
        bls_entry,
        sftl_map_runs,
        linux_bytes,
        initrd_bytes,
        devicetree_bytes,
        chosen: evidence.chosen,
        root_device: root.source.clone(),
        root_filesystem: root.fstype.clone(),
        boot_device: boot.source.clone(),
        boot_filesystem: boot.fstype.clone(),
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
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::{json, Value};

    const BOOT: &str = "12345678-1234-4abc-8def-123456789abc";
    const READY_PATH: &str = "/run/omarchy-session/ready.json";

    fn evidence() -> Value {
        json!({
            "chosen": {
                BLS_ENTRY: "omarchy-a",
                DEVICETREE_BYTES: "9876",
                INITRD_BYTES: "4567",
                LINUX_BYTES: "12345678",
                MAP_RUNS: "42"
            },
            "kernel_boot_id": BOOT,
            "kind": SESSION_KIND,
            "mounts": {
                "/": {"fstype": "ext4", "source": "/dev/applesftl0p3"},
                "/boot": {"fstype": "vfat", "source": "/dev/applesftl0p4"}
            },
            "ready": {
                "boot_id": BOOT,
                "path": READY_PATH,
                "sha256": "a".repeat(64),
                "shell_pid": 321,
                "shell_uid": 1000,
                "wayland_socket": "/run/user/1000/wayland-1",
                "wayland_socket_uid": 1000
            },
            "schema": 1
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
            .push(b"ORCHARD SESSION READY 1 not+url\n", READY_PATH)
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
}
