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

/// Which usbmux the requests for `socket` go to: the one asked for, unless
/// it is the system's usbmuxd on Linux and orchard's own takes its place.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    /// The socket as given: the system's usbmuxd (or a test's).
    Given,
    /// orchard's own, served by this process or another orchard process.
    Own(orchard_usbmux_direct::Served),
    /// orchard's own couldn't start; the system's socket stays.
    OwnFailed(String),
}

/// Where requests for `socket` go, and which way that is. orchard's own
/// stays once it serves (in this process or another): the devices are
/// then claimed by it, and a usbmuxd started later can't reach them.
fn route(socket: &Path) -> (PathBuf, Route) {
    if socket != Path::new(SOCKET) || !cfg!(target_os = "linux") {
        return (socket.to_owned(), Route::Given);
    }
    let own = orchard_usbmux_direct::socket_path();
    if UnixStream::connect(&own).is_ok() {
        return (own, Route::Own(orchard_usbmux_direct::Served::Elsewhere));
    }
    if answers(socket) {
        return (socket.to_owned(), Route::Given);
    }
    match orchard_usbmux_direct::serve() {
        Ok((path, served)) => (path, Route::Own(served)),
        Err(e) => (socket.to_owned(), Route::OwnFailed(e.to_string())),
    }
}

/// The socket to send requests for `socket` to; the run log says which
/// way they go, once and whenever that changes.
fn routed(socket: &Path) -> PathBuf {
    static SAID: std::sync::Mutex<Option<(PathBuf, Route)>> = std::sync::Mutex::new(None);
    let (path, how) = route(socket);
    if socket == Path::new(SOCKET) {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        // Here and elsewhere are the same way for the log.
        let same = |a: &Route, b: &Route| matches!((a, b), (Route::Own(_), Route::Own(_))) || a == b;
        if !said.as_ref().is_some_and(|(p, h)| *p == path && same(h, &how)) {
            let line = match &how {
                Route::Given => format!("through the system's usbmuxd ({})", path.display()),
                Route::Own(orchard_usbmux_direct::Served::Here) => {
                    format!("usbmuxd doesn't answer; orchard talks to devices running iOS over USB itself (served here at {})", path.display())
                }
                Route::Own(orchard_usbmux_direct::Served::Elsewhere) => {
                    format!("usbmuxd doesn't answer; through orchard's own usbmux of another orchard process ({})", path.display())
                }
                Route::OwnFailed(e) => format!("usbmuxd doesn't answer, and orchard's own usbmux couldn't start: {e}"),
            };
            eprintln!("{} usbmux: {line}", crate::install::stamp());
            *said = Some((path.clone(), how));
        }
    }
    path
}

/// Whether requests for `socket` go to orchard's own usbmux: then orchard
/// also pairs with the device itself, as usbmuxd's preflight would.
pub fn is_own(socket: &Path) -> bool {
    matches!(route(socket).1, Route::Own(_))
}

/// What the installer says about a connected device that doesn't answer:
/// on Linux without a usbmux that answers (the system's or orchard's own),
/// no device running iOS ever can (and none shows "Trust This Computer"),
/// so the usbmuxd notice says that; otherwise a replug.
pub fn unresponsive_text() -> &'static str {
    unresponsive_text_for(cfg!(target_os = "linux"), problem().is_none())
}

fn unresponsive_text_for(linux: bool, usbmuxd_answers: bool) -> &'static str {
    if linux && !usbmuxd_answers {
        "This computer can't talk to devices running iOS: usbmuxd isn't running."
    } else {
        "A device is connected but isn't responding. Unplug the cable at the device and plug it back in."
    }
}

/// Whether usbmuxd answers at `socket`: a socket file that refuses is a
/// usbmuxd that stopped (it leaves the file behind).
pub fn answers(socket: &Path) -> bool {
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
/// system and always answers).
pub fn problem() -> Option<Problem> {
    // orchard's own usbmux takes usbmuxd's place where it can start.
    if answers(Path::new(SOCKET)) || is_own(Path::new(SOCKET)) {
        return None;
    }
    let installed = ["/usr/sbin/usbmuxd", "/usr/bin/usbmuxd", "/sbin/usbmuxd", "/usr/local/sbin/usbmuxd", "/usr/local/bin/usbmuxd"].iter().any(|p| Path::new(p).is_file());
    let on_path = |name: &str| ["/usr/bin", "/bin", "/usr/sbin", "/sbin"].iter().any(|d| Path::new(d).join(name).is_file());
    Some(Problem { installed, command: fix(installed, &on_path) })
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

fn open(socket: &Path) -> Result<UnixStream> {
    let stream = UnixStream::connect(routed(socket)).map_err(|e| {
        // Normal while no device runs iOS: udev starts usbmuxd for one.
        Error::new(Code::NotFound, format!("usbmuxd is not running ({e})"))
            .hint("on Linux it runs while a device running iOS is connected; with one connected, start it (systemctl restart usbmuxd) or install the usbmuxd package")
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

/// The devices usbmuxd knows.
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
pub fn delete_pair_record(socket: &Path, udid: &str) -> Result<()> {
    let mut stream = open(socket)?;
    let mut message = request("DeletePairRecord");
    message.insert("PairRecordID".into(), udid.into());
    send(&mut stream, 5, message)?;
    receive(&mut stream).map(drop)
}

/// This computer's SystemBUID, as usbmux keeps it (ReadBUID).
pub fn buid(socket: &Path) -> Result<String> {
    let mut stream = open(socket)?;
    send(&mut stream, 6, request("ReadBUID"))?;
    receive(&mut stream)?.get("BUID").and_then(Value::as_string).map(str::to_owned).ok_or_else(|| fail("usbmux gave no BUID"))
}

/// A stream to `port` on the device with this UDID, over USB.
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
    fn linux_without_usbmuxd_says_so() {
        assert!(unresponsive_text_for(true, false).contains("usbmuxd isn't running"));
        assert!(unresponsive_text_for(true, true).contains("isn't responding"));
        assert!(unresponsive_text_for(false, false).contains("isn't responding"), "macOS has its own");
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
