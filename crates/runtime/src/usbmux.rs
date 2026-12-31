//! A connection to a TCP port on a device running iOS or iPadOS, through
//! the computer's usbmuxd (the daemon Finder and iTunes use; on Linux the
//! `usbmuxd` package). The companion's helper listens on such a port.
//!
//! usbmuxd's protocol: a 16-byte little-endian header (length including the
//! header, version 1, message type 8 for property lists, tag), then an XML
//! property list. After a successful `Connect`, the socket carries the
//! device port's bytes.
//!
//! On Linux without a usbmuxd that answers, the requests for [`SOCKET`]
//! go to orchard's own (orchard_usbmux_direct): the same protocol on a
//! private socket, served by the first orchard process that needs it,
//! which talks to the devices over USB itself. Nothing to install.
use orchard_cache::{Code, Error, Result};
use plist::{Dictionary, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SOCKET: &str = "/var/run/usbmuxd";

/// Which usbmux requests for the system's socket go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// The system's usbmuxd: it answers, or it is installed (udev starts
    /// it when a device running iOS arrives, `usbmuxd -x` ends it when the
    /// last one leaves), or this isn't Linux.
    System,
    /// orchard's own: Linux without usbmuxd installed.
    Own,
}

/// Where usbmuxd would be if it were installed: its program, or its udev
/// rule (which starts it).
const PROGRAMS: [&str; 5] = ["usr/sbin/usbmuxd", "usr/bin/usbmuxd", "sbin/usbmuxd", "usr/local/sbin/usbmuxd", "usr/local/bin/usbmuxd"];
const RULE_DIRS: [&str; 3] = ["usr/lib/udev/rules.d", "lib/udev/rules.d", "etc/udev/rules.d"];

/// Whether usbmuxd's program is under `root`.
fn program_in(root: &Path) -> bool {
    PROGRAMS.iter().any(|p| root.join(p).is_file())
}

/// Whether usbmuxd is installed under `root`: its program or a
/// `*usbmuxd*.rules`.
fn installed_in(root: &Path) -> bool {
    program_in(root)
        || RULE_DIRS.iter().any(|d| {
            std::fs::read_dir(root.join(d)).is_ok_and(|entries| {
                entries.flatten().any(|e| e.file_name().to_str().is_some_and(|n| n.contains("usbmuxd") && n.ends_with(".rules")))
            })
        })
}

/// The way, from what is true now; the system's socket is asked first,
/// on every request.
fn way_for(linux: bool, system_answers: bool, installed: bool) -> Way {
    if !linux || system_answers || installed {
        Way::System
    } else {
        Way::Own
    }
}

fn way() -> Way {
    let linux = cfg!(target_os = "linux");
    way_for(linux, linux && answers(Path::new(SOCKET)), linux && installed_in(Path::new("/")))
}

/// Where orchard's own server writes what it does: the cache's logs.
fn own_log() -> Option<PathBuf> {
    let logs = orchard_cache::store::default_dir().ok()?.join("logs");
    std::fs::create_dir_all(&logs).ok()?;
    let log = logs.join("usbmuxd.log");
    // Kept small: started again, a log over 1 MB starts afresh.
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::remove_file(&log);
    }
    Some(log)
}

/// orchard's own server, started (detached: `PROGRAM usbmuxd`) where it
/// doesn't answer.
fn own() -> std::io::Result<PathBuf> {
    if cfg!(test) {
        // A test program would run its tests again as the server.
        return orchard_usbmux_direct::socket_path();
    }
    let program = std::env::current_exe()?;
    orchard_usbmux_direct::ensure(&program, own_log().as_deref(), Duration::from_secs(5))
}

/// The argument that makes an orchard program orchard's own usbmux server.
pub const OWN_COMMAND: &str = orchard_usbmux_direct::COMMAND;

/// Refuses while a demo is on (`orchard_usb::guard`), naming the caller.
#[track_caller]
fn sealed(what: &str) -> Result<()> {
    match orchard_usb::guard::sealed() {
        true => Err(Error::new(Code::Refused, orchard_usb::guard::refusal(what, std::panic::Location::caller()))),
        false => Ok(()),
    }
}

/// `orchard usbmuxd`: orchard's own usbmux server, started detached by the
/// first orchard process that needs it; it ends after a minute with no
/// client and no device, or once the system's usbmuxd answers.
pub fn serve_own() -> Result<()> {
    sealed("serving usbmuxd")?;
    orchard_usbmux_direct::run(|| answers(Path::new(SOCKET))).map_err(Error::from)
}

/// Where requests for `socket` go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// The socket as given: the system's usbmuxd (or a test's).
    Given(PathBuf),
    /// orchard's own server's socket.
    Own(PathBuf),
}

/// Where requests for `socket` go; the run log says which way, once and
/// whenever that changes.
fn routed(socket: &Path) -> Target {
    if socket != Path::new(SOCKET) {
        return Target::Given(socket.to_owned());
    }
    let (target, line) = match way() {
        Way::System => (Target::Given(socket.to_owned()), format!("through the system's usbmuxd ({})", socket.display())),
        Way::Own => match own() {
            Ok(path) => {
                let line = format!("usbmuxd isn't installed; orchard talks to devices running iOS over USB itself ({})", path.display());
                (Target::Own(path), line)
            }
            Err(e) => (Target::Given(socket.to_owned()), format!("usbmuxd isn't installed, and orchard's own usbmux didn't start: {e}")),
        },
    };
    static SAID: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.as_deref() != Some(line.as_str()) {
        orchard_cache::note!("{} usbmux: {line}", crate::install::stamp());
        *said = Some(line);
    }
    target
}

/// Whether requests for `socket` go to orchard's own usbmux: then orchard
/// also pairs with the device itself, as usbmuxd's preflight would.
pub fn is_own(socket: &Path) -> bool {
    socket == Path::new(SOCKET) && way() == Way::Own
}

/// What the installer says about a connected device that doesn't answer:
/// on Linux without a usbmux that answers (the system's or orchard's own),
/// no device running iOS ever can (and none shows "Trust This Computer"),
/// so the usbmuxd notice says that; otherwise a replug.
pub fn unresponsive_text() -> &'static str {
    unresponsive_text_for(problem().is_some())
}

/// The same, from what is known about usbmux already (the flow's state).
pub fn unresponsive_text_for(usbmux_problem: bool) -> &'static str {
    if usbmux_problem {
        "This computer can't talk to devices running iOS: usbmuxd isn't running."
    } else {
        "A device is connected but isn't responding. Unplug the cable at the device and plug it back in."
    }
}

/// Whether usbmuxd answers at `socket`: a socket file that refuses is a
/// usbmuxd that stopped (it leaves the file behind).
pub fn answers(socket: &Path) -> bool {
    // In a demo the system's usbmuxd is not asked (a test's own socket is).
    if orchard_usb::guard::sealed() && socket == Path::new(SOCKET) {
        return false;
    }
    UnixStream::connect(socket).is_ok()
}

/// What is wrong with usbmuxd while a device running iOS is on USB, if
/// anything. usbmuxd runs only while such a device is there: udev starts
/// it when one arrives and stops it when the last one leaves
/// (39-usbmuxd.rules, `usbmuxd -x`), so it not answering matters only then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Installed, but not answering; else not installed at all.
    pub installed: bool,
    /// The command that fixes it on this computer, where one is known.
    pub command: Option<String>,
}

/// usbmuxd's problem now, None when it answers (macOS: it is part of the
/// system and always answers), or where it isn't installed and orchard's
/// own answers instead. Asks, starts nothing.
pub fn problem() -> Option<Problem> {
    if orchard_usb::guard::sealed() {
        return None;
    }
    let root = Path::new("/");
    let own_answers = || cfg!(target_os = "linux") && orchard_usbmux_direct::answers();
    let on_path = |name: &str| ["/usr/bin", "/bin", "/usr/sbin", "/sbin"].iter().any(|d| Path::new(d).join(name).is_file());
    problem_for(answers(Path::new(SOCKET)), program_in(root), installed_in(root), &own_answers, &on_path)
}

fn problem_for(system_answers: bool, program: bool, installed: bool, own_answers: &dyn Fn() -> bool, on_path: &dyn Fn(&str) -> bool) -> Option<Problem> {
    if system_answers || (!installed && own_answers()) {
        return None;
    }
    Some(Problem { installed: program, command: fix(program, on_path) })
}

/// The command that starts (installed) or installs usbmuxd, from what is on
/// this computer (`on_path`): systemd starts it; a package manager installs it.
fn fix(installed: bool, on_path: &dyn Fn(&str) -> bool) -> Option<String> {
    if installed {
        return Some(if on_path("systemctl") { "sudo systemctl restart usbmuxd".into() } else { "sudo usbmuxd".into() });
    }
    [
        ("apt-get", "sudo apt-get install -y usbmuxd"),
        ("dnf", "sudo dnf install -y usbmuxd"),
        ("pacman", "sudo pacman -S --needed usbmuxd"),
        ("zypper", "sudo zypper install usbmuxd"),
        ("apk", "sudo apk add usbmuxd"),
        ("xbps-install", "sudo xbps-install -y usbmuxd"),
    ]
    .iter()
    .find(|(manager, _)| on_path(manager))
    .map(|(_, line)| (*line).to_owned())
}

const PLIST: u32 = 8;
const VERSION: u32 = 1;
const MAX_MESSAGE: u32 = 1 << 20;

/// A device usbmuxd knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// usbmuxd's number for it, valid while it stays connected.
    pub id: u64,
    pub udid: String,
    pub usb: bool,
}

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::Network, message.into())
}

fn send(stream: &mut UnixStream, tag: u32, message: Dictionary) -> Result<()> {
    let mut body = Vec::new();
    Value::Dictionary(message).to_writer_xml(&mut body).map_err(|e| fail(e.to_string()))?;
    let mut out = Vec::with_capacity(16 + body.len());
    for v in [16 + body.len() as u32, VERSION, PLIST, tag] {
        out.extend(v.to_le_bytes());
    }
    out.extend(body);
    stream.write_all(&out)?;
    Ok(())
}

fn receive(stream: &mut UnixStream) -> Result<Dictionary> {
    let mut header = [0u8; 16];
    stream.read_exact(&mut header)?;
    let field = |i: usize| u32::from_le_bytes(header[4 * i..4 * i + 4].try_into().unwrap());
    let len = field(0);
    if !(16..=MAX_MESSAGE).contains(&len) || field(2) != PLIST {
        return Err(fail("usbmuxd sent an unexpected message"));
    }
    let mut body = vec![0u8; len as usize - 16];
    stream.read_exact(&mut body)?;
    Value::from_reader(std::io::Cursor::new(body))
        .ok()
        .and_then(Value::into_dictionary)
        .ok_or_else(|| fail("usbmuxd's message is not a property list"))
}

fn request(kind: &str) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("MessageType".into(), kind.into());
    d.insert("ClientVersionString".into(), "orchard-installer".into());
    d.insert("ProgName".into(), "orchard-installer".into());
    d
}

#[track_caller]
fn open(socket: &Path) -> Result<UnixStream> {
    // The system's usbmuxd, and orchard's own: never in a demo. A socket
    // given elsewhere is a file of this computer's (a test's server).
    if socket == Path::new(SOCKET) {
        sealed("asking usbmuxd")?;
    }
    let stream = match routed(socket) {
        Target::Given(path) => UnixStream::connect(path),
        // Checked to be this user's server.
        Target::Own(_) => orchard_usbmux_direct::connect(),
    }
    .map_err(|e| {
        // Normal while no device runs iOS: udev starts usbmuxd for one.
        Error::new(Code::NotFound, format!("usbmuxd is not running ({e})"))
            .hint("on Linux it runs while a device running iOS is connected; with one connected, start it (systemctl restart usbmuxd) or install the usbmuxd package")
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

/// The devices usbmuxd knows.
#[track_caller]
pub fn devices(socket: &Path) -> Result<Vec<Device>> {
    let mut stream = open(socket)?;
    send(&mut stream, 1, request("ListDevices"))?;
    let reply = receive(&mut stream)?;
    let list = reply.get("DeviceList").and_then(Value::as_array).ok_or_else(|| fail("usbmuxd listed no devices"))?;
    let mut out = Vec::new();
    for entry in list {
        let Some(d) = entry.as_dictionary() else { continue };
        let props = d.get("Properties").and_then(Value::as_dictionary);
        let id = d.get("DeviceID").or_else(|| props?.get("DeviceID")).and_then(Value::as_unsigned_integer);
        let udid = props.and_then(|p| p.get("SerialNumber")).and_then(Value::as_string);
        let usb = props.and_then(|p| p.get("ConnectionType")).and_then(Value::as_string) == Some("USB");
        if let (Some(id), Some(udid)) = (id, udid) {
            out.push(Device { id, udid: udid.to_ascii_lowercase(), usb });
        }
    }
    Ok(out)
}

/// This program's input and output piped to `port` on the device `udid`,
/// until either side closes: what `ssh` runs as its ProxyCommand to reach a
/// device over the cable (`PROGRAM usbmux-proxy PORT UDID`).
pub fn proxy(port: u16, udid: &str) -> Result<()> {
    let stream = connect(Path::new(SOCKET), udid, port).map_err(|e| e.context("connecting to the device"))?;
    let mut to_device = stream.try_clone().map_err(|e| Error::from(e).context("sharing the connection"))?;
    let mut from_device = stream;
    std::thread::spawn(move || {
        let mut buffer = [0u8; 65536];
        let mut stdin = std::io::stdin().lock();
        while let Ok(n @ 1..) = stdin.read(&mut buffer) {
            if to_device.write_all(&buffer[..n]).is_err() {
                break;
            }
        }
        let _ = to_device.shutdown(std::net::Shutdown::Write);
    });
    let mut buffer = [0u8; 65536];
    let mut stdout = std::io::stdout().lock();
    while let Ok(n @ 1..) = from_device.read(&mut buffer) {
        if stdout.write_all(&buffer[..n]).and_then(|()| stdout.flush()).is_err() {
            break;
        }
    }
    Ok(())
}

/// What this computer and the device agreed on when the user tapped Trust:
/// usbmuxd keeps it, by the device's UDID. Without one the device has not
/// trusted this computer.
#[track_caller]
pub fn pair_record(socket: &Path, udid: &str) -> Result<Dictionary> {
    // The record is named as the device writes its UDID: the old 40-digit
    // ones in lower case, the newer ones in upper case.
    for id in [udid.to_owned(), udid.to_ascii_uppercase(), udid.to_ascii_lowercase()] {
        let mut stream = open(socket)?;
        let mut message = request("ReadPairRecord");
        message.insert("PairRecordID".into(), id.into());
        send(&mut stream, 3, message)?;
        let reply = receive(&mut stream)?;
        let Some(data) = reply.get("PairRecordData").and_then(Value::as_data) else { continue };
        return Value::from_reader(std::io::Cursor::new(data))
            .ok()
            .and_then(Value::into_dictionary)
            .ok_or_else(|| fail("usbmuxd's pair record is not a property list"));
    }
    Err(Error::new(Code::Refused, "the device has not trusted this computer").hint("unlock the device and tap Trust"))
}

/// Keeps `record` as the pair record of the device `udid` (usbmuxd's
/// SavePairRecord): after this computer paired with it itself.
#[track_caller]
pub fn save_pair_record(socket: &Path, udid: &str, record: &Dictionary) -> Result<()> {
    let mut data = Vec::new();
    Value::Dictionary(record.clone()).to_writer_xml(&mut data).map_err(|e| fail(e.to_string()))?;
    let mut stream = open(socket)?;
    let mut message = request("SavePairRecord");
    message.insert("PairRecordID".into(), udid.into());
    message.insert("PairRecordData".into(), Value::Data(data));
    send(&mut stream, 4, message)?;
    match receive(&mut stream)?.get("Number").and_then(Value::as_unsigned_integer) {
        Some(0) => Ok(()),
        other => Err(fail(format!("usbmux didn't keep the pair record ({other:?})"))),
    }
}

/// Forgets the pair record of the device `udid` (usbmuxd's
/// DeletePairRecord): the device took its trust back.
#[track_caller]
pub fn delete_pair_record(socket: &Path, udid: &str) -> Result<()> {
    let mut stream = open(socket)?;
    let mut message = request("DeletePairRecord");
    message.insert("PairRecordID".into(), udid.into());
    send(&mut stream, 5, message)?;
    receive(&mut stream).map(drop)
}

/// This computer's SystemBUID, as usbmux keeps it (ReadBUID).
#[track_caller]
pub fn buid(socket: &Path) -> Result<String> {
    let mut stream = open(socket)?;
    send(&mut stream, 6, request("ReadBUID"))?;
    receive(&mut stream)?.get("BUID").and_then(Value::as_string).map(str::to_owned).ok_or_else(|| fail("usbmux gave no BUID"))
}

/// A stream to `port` on the device with this UDID, over USB.
#[track_caller]
pub fn connect(socket: &Path, udid: &str, port: u16) -> Result<UnixStream> {
    let udid = udid.to_ascii_lowercase();
    let device = devices(socket)?
        .into_iter()
        .find(|d| d.usb && d.udid.replace('-', "") == udid.replace('-', ""))
        .ok_or_else(|| Error::new(Code::NotFound, "usbmuxd doesn't see the device on USB"))?;
    let mut stream = open(socket)?;
    let mut message = request("Connect");
    message.insert("DeviceID".into(), Value::Integer(device.id.into()));
    // usbmuxd takes the port in network byte order.
    message.insert("PortNumber".into(), Value::Integer(u64::from(port.swap_bytes()).into()));
    send(&mut stream, 2, message)?;
    // usbmuxd answers at once for a device that takes connections; a
    // device that is locked since its start, or asleep, gives no answer.
    let reply = receive(&mut stream).map_err(|e| match e.code {
        Code::Io => Error::new(Code::Timeout, "the device does not answer over the cable").hint("unlock the device and keep it awake"),
        _ => e,
    })?;
    match reply.get("Number").and_then(Value::as_unsigned_integer) {
        Some(0) => {
            stream.set_read_timeout(None)?;
            Ok(stream)
        }
        // 3: connection refused by the device (nothing listens on the port).
        Some(3) => Err(Error::new(Code::NotFound, format!("nothing listens on port {port} on the device"))),
        other => Err(fail(format!("usbmuxd refused the connection ({other:?})"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A usbmuxd that knows one device and echoes on its port 4242.
    fn fake(path: &Path) {
        let listener = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut s = stream.unwrap();
                let Ok(m) = receive(&mut s) else { continue };
                let mut reply = Dictionary::new();
                match m.get("MessageType").and_then(Value::as_string) {
                    Some("ListDevices") => {
                        let mut props = Dictionary::new();
                        props.insert("SerialNumber".into(), "0123456789ABCDEF0123456789ABCDEF01234567".into());
                        props.insert("ConnectionType".into(), "USB".into());
                        let mut d = Dictionary::new();
                        d.insert("DeviceID".into(), Value::Integer(7.into()));
                        d.insert("Properties".into(), Value::Dictionary(props));
                        reply.insert("DeviceList".into(), Value::Array(vec![Value::Dictionary(d)]));
                        send(&mut s, 1, reply).unwrap();
                    }
                    Some("Connect") => {
                        let port = m.get("PortNumber").and_then(Value::as_unsigned_integer).unwrap() as u16;
                        let ok = m.get("DeviceID").and_then(Value::as_unsigned_integer) == Some(7) && port.swap_bytes() == 4242;
                        reply.insert("MessageType".into(), "Result".into());
                        reply.insert("Number".into(), Value::Integer(if ok { 0 } else { 3 }.into()));
                        send(&mut s, 2, reply).unwrap();
                        if ok {
                            let mut buf = [0u8; 5];
                            s.read_exact(&mut buf).unwrap();
                            s.write_all(&buf).unwrap();
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    #[test]
    fn lists_devices_and_connects_to_a_port() {
        let path = std::env::temp_dir().join(format!("usbmuxd-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        fake(&path);
        let listed = devices(&path).unwrap();
        assert_eq!(listed, [Device { id: 7, udid: "0123456789abcdef0123456789abcdef01234567".into(), usb: true }]);
        let mut s = connect(&path, "0123456789ABCDEF0123456789ABCDEF01234567", 4242).unwrap();
        s.write_all(b"hello").unwrap();
        let mut back = [0u8; 5];
        s.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"hello");
        let refused = connect(&path, "0123456789abcdef0123456789abcdef01234567", 1).unwrap_err();
        assert!(refused.to_string().contains("nothing listens"));
        assert!(connect(&path, "ffff", 4242).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_usbmux_problem_is_said_else_a_replug() {
        assert!(unresponsive_text_for(true).contains("usbmuxd isn't running"));
        assert!(unresponsive_text_for(false).contains("isn't responding"));
    }

    #[test]
    fn usbmuxd_counts_as_installed_by_its_program_or_its_udev_rule() {
        let root = tempfile::tempdir().unwrap();
        assert!(!installed_in(root.path()));
        let rules = root.path().join("usr/lib/udev/rules.d");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::write(rules.join("60-other.rules"), "").unwrap();
        assert!(!installed_in(root.path()));
        std::fs::write(rules.join("39-usbmuxd.rules"), "").unwrap();
        assert!(installed_in(root.path()) && !program_in(root.path()), "the rule alone: udev starts it");
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(other.path().join("usr/sbin")).unwrap();
        std::fs::write(other.path().join("usr/sbin/usbmuxd"), "").unwrap();
        assert!(installed_in(other.path()) && program_in(other.path()));
    }

    /// orchard's own only on Linux without usbmuxd installed: where it is
    /// installed but idle, udev starts it for the device, and the two
    /// must not fight over it.
    #[test]
    fn orchard_uses_its_own_usbmux_only_where_usbmuxd_isnt_installed() {
        assert_eq!(way_for(true, false, false), Way::Own);
        assert_eq!(way_for(true, false, true), Way::System, "installed but idle");
        assert_eq!(way_for(true, true, false), Way::System, "answers: asked first");
        assert_eq!(way_for(false, false, false), Way::System, "macOS");
    }

    #[test]
    fn the_problem_is_none_only_when_a_usbmux_answers() {
        let none = |_: &str| false;
        let yes = || true;
        let no = || false;
        assert_eq!(problem_for(true, true, true, &no, &none), None);
        // Not installed: orchard's own counts only if it answers.
        assert_eq!(problem_for(false, false, false, &yes, &none), None);
        assert_eq!(problem_for(false, false, false, &no, &none), Some(Problem { installed: false, command: None }));
        // Installed but not running: its notice stays, whatever orchard's own does.
        let systemd = |n: &str| n == "systemctl";
        assert_eq!(problem_for(false, true, true, &yes, &systemd), Some(Problem { installed: true, command: Some("sudo systemctl restart usbmuxd".into()) }));
    }

    #[test]
    fn a_socket_file_that_refuses_is_a_stopped_usbmuxd() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usbmuxd");
        assert!(!answers(&path), "no file");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(answers(&path));
        drop(listener);
        assert!(path.exists() && !answers(&path), "the file stays when it stops");
    }

    #[test]
    fn the_fix_is_the_command_for_this_computer() {
        let has = |names: &'static [&'static str]| move |n: &str| names.contains(&n);
        assert_eq!(fix(true, &has(&["systemctl", "pacman"])).as_deref(), Some("sudo systemctl restart usbmuxd"));
        assert_eq!(fix(true, &has(&["apk"])).as_deref(), Some("sudo usbmuxd"));
        assert_eq!(fix(false, &has(&["systemctl", "pacman"])).as_deref(), Some("sudo pacman -S --needed usbmuxd"));
        assert_eq!(fix(false, &has(&["systemctl", "apt-get"])).as_deref(), Some("sudo apt-get install -y usbmuxd"));
        assert_eq!(fix(false, &has(&[])), None);
    }

}
